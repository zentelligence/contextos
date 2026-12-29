//! Records of a SQLite-primary base are searched and linked as notes are: by the text, semantic, blended, and graph
//! queries and by the link tools, from the moment they are written until they are deleted, and never dropped from an
//! index because their base cannot be read for a while.

mod support;

use contextos_mcp::{ContextOsServer, EmbeddingConfig, EmbeddingProvider};
use rmcp::ServiceExt;
use serde_json::{Value, json};
use support::embedding_stub::EmbeddingStub;
use support::record_vault::{BoxError, RecordVault, SQLITE, ok, sidecar};

const DUNE: &str = "memory/reading/dune.md";
const EMMA: &str = "memory/reading/shelf/emma.md";
const PLAIN: &str = "topics/plain.md";

/// A record's note text whose body holds `word` and a link to `link`.
fn record(id: &str, word: &str, link: &str) -> String {
    format!("---\nid: {id}\nstate: next\ntitle: The {word} record\ndescription: About {word}\n---\n{word} [[{link}]]\n")
}

/// A vault, its embedding stub, and a runtime, since servers with semantic search are built and dropped outside one.
struct Fixture {
    vault: RecordVault,
    stub: EmbeddingStub,
    runtime: tokio::runtime::Runtime,
}

impl Fixture {
    fn new() -> Result<Self, BoxError> {
        let vault = RecordVault::sqlite()?;
        vault.put(PLAIN, "---\ntitle: Plain\n---\nplainword [[memory/reading/dune]]\n")?;
        Ok(Self {
            vault,
            stub: EmbeddingStub::start()?,
            runtime: tokio::runtime::Builder::new_multi_thread().enable_all().build()?,
        })
    }

    fn server(&self) -> Result<ContextOsServer, BoxError> {
        self.server_excluding(Vec::new())
    }

    fn server_excluding(&self, exclude: Vec<String>) -> Result<ContextOsServer, BoxError> {
        let mut config = RecordVault::config(self.vault.vault.path(), self.vault.state.path())?;
        // A managed index names its folder's records, and is itself indexed only when next looked for.
        config.vaults[0].index_md.enabled = false;
        config.vaults[0].resources_list_include = vec!["memory/**".to_owned()];
        let search = &mut config.vaults[0].search;
        search.exclude = exclude;
        search.semantic = true;
        search.embedding = EmbeddingConfig {
            provider: EmbeddingProvider::OpenaiCompatible,
            model: "stub".to_owned(),
            endpoint: self.stub.endpoint(),
            api_key: "sk-stub".to_owned(),
            api_key_env: String::new(),
            model_directory: None,
        };
        Ok(ContextOsServer::try_from(config)?)
    }

    fn ok(&self, server: &ContextOsServer, name: &'static str, arguments: Value) -> Result<Value, BoxError> {
        self.runtime.block_on(ok(server, name, arguments))
    }

    fn write(&self, server: &ContextOsServer, path: &str, content: &str) -> Result<(), BoxError> {
        self.ok(server, "fs_write_file", json!({"path": path, "content": content}))?;
        Ok(())
    }

    /// Two records, the first linked from a note, the second linked from the first.
    fn seed(&self, server: &ContextOsServer) -> Result<(), BoxError> {
        self.write(server, EMMA, &record("emma", "matchmaking", "topics/plain"))?;
        self.write(server, DUNE, &record("dune", "sandworm", "memory/reading/shelf/emma"))
    }

    /// The paths `query_text` finds for `word`.
    fn text(&self, server: &ContextOsServer, word: &str) -> Result<Vec<String>, BoxError> {
        let found = self.ok(server, "query_text", json!({"query": word, "limit": 50}))?;
        // A folder's managed index names its records, so it matches their titles beside them.
        Ok(paths(&found, "hits")
            .into_iter()
            .filter(|path| !path.ends_with("index.md"))
            .collect())
    }

    /// The paths `query_semantic` can return, after embedding whatever is queued.
    fn semantic(&self, server: &ContextOsServer) -> Result<Vec<String>, BoxError> {
        // The first call embeds what is queued; one with nothing queued walks the whole vault.
        for _ in 0..2 {
            self.ok(server, "query_index_rebuild", json!({"index": "semantic"}))?;
        }
        let found = self.ok(server, "query_semantic", json!({"query": "sandworm", "limit": 50}))?;
        Ok(paths(&found, "hits"))
    }

    /// The notes that link to `path`, by the link graph, which answers for a record that cannot be read too.
    fn backlinks(&self, server: &ContextOsServer, path: &str) -> Result<Vec<String>, BoxError> {
        let found = self.ok(server, "query_graph", json!({"operation": "backlinks", "from": path}))?;
        Ok(paths_of(&found, "edges", "from"))
    }

    /// The documents each index holds: text, graph nodes, and semantic.
    fn counts(&self, server: &ContextOsServer) -> Result<[u64; 4], BoxError> {
        let status = self.ok(server, "query_index_status", json!({}))?;
        let count = |index: &str, field: &str| {
            status[index][field]
                .as_u64()
                .ok_or_else(|| format!("no {index}.{field} in {status}"))
        };
        Ok([
            count("text", "documents")?,
            count("graph", "nodes")?,
            count("semantic", "documents")?,
            count("text", "stale_estimate")?,
        ])
    }

    fn database(&self) -> Result<std::path::PathBuf, BoxError> {
        self.vault.databases()?.pop().ok_or_else(|| "no database".into())
    }
}

fn paths(result: &Value, list: &str) -> Vec<String> {
    paths_of(result, list, "path")
}

fn paths_of(result: &Value, list: &str, field: &str) -> Vec<String> {
    let mut found: Vec<String> = result[list]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry[field].as_str().map(str::to_owned))
        .collect();
    found.sort();
    found.dedup();
    found
}

#[test]
fn a_written_record_is_found_by_every_query_and_link_tool() -> Result<(), BoxError> {
    let fixture = Fixture::new()?;
    let server = fixture.server()?;
    fixture.seed(&server)?;

    assert_eq!(fixture.text(&server, "sandworm")?, [DUNE]);
    let text = fixture.ok(&server, "query_text", json!({"query": "sandworm"}))?;
    let hit = text["hits"]
        .as_array()
        .and_then(|hits| hits.iter().find(|hit| hit["path"] == json!(DUNE)))
        .ok_or("no text hit for the record")?;
    assert_eq!(hit["title"], json!("The sandworm record"), "{hit}");
    assert_eq!(hit["metadata"]["description"], json!("About sandworm"), "{hit}");
    assert!(hit["modified"].is_string(), "{hit}");

    let semantic = fixture.semantic(&server)?;
    assert!(semantic.contains(&DUNE.to_owned()), "{semantic:?}");
    assert!(semantic.contains(&EMMA.to_owned()), "{semantic:?}");
    let described = fixture.ok(&server, "query_semantic", json!({"query": "sandworm", "limit": 50}))?;
    let hit = described["hits"]
        .as_array()
        .and_then(|hits| hits.iter().find(|hit| hit["path"] == json!(DUNE)))
        .ok_or("no semantic hit for the record")?;
    assert_eq!(hit["metadata"]["description"], json!("About sandworm"), "{hit}");

    let blended = fixture.ok(&server, "query_blended", json!({"query": "sandworm"}))?;
    assert!(paths(&blended, "hits").contains(&DUNE.to_owned()), "{blended}");

    let graph = fixture.ok(&server, "query_graph", json!({"operation": "neighbours", "from": DUNE}))?;
    assert_eq!(paths(&graph, "nodes"), [DUNE, EMMA, PLAIN], "{graph}");
    let out = fixture.ok(&server, "links_read", json!({"path": DUNE, "direction": "both"}))?;
    assert_eq!(paths_of(&out, "outgoing", "resolved"), [EMMA], "{out}");
    assert_eq!(paths_of(&out, "incoming", "source"), [PLAIN], "{out}");
    let unresolved = fixture.ok(&server, "query_graph", json!({"operation": "unresolved"}))?;
    assert!(!unresolved.to_string().contains("memory/reading/"), "{unresolved}");
    Ok(())
}

#[test]
fn a_link_is_added_between_records_and_read_back() -> Result<(), BoxError> {
    let fixture = Fixture::new()?;
    let linking = format!("{SQLITE}link_fields:\n  related:\n    inverse: related\n");
    fixture.vault.put(
        "templates/reading.md",
        "---\ntype: book\ncolumns:\n  state: {type: text}\n  related: {type: list}\n---\n",
    )?;
    fixture.vault.put("memory/reading.md", &sidecar(0, &linking))?;
    let server = fixture.server()?;
    fixture.seed(&server)?;

    fixture.ok(
        &server,
        "frontmatter_link",
        json!({"path": DUNE, "operations": [{"op": "add", "field": "related", "target": "emma"}]}),
    )?;

    assert!(
        fixture.backlinks(&server, EMMA)?.contains(&DUNE.to_owned()),
        "the added link is in the graph"
    );
    assert!(
        fixture.backlinks(&server, DUNE)?.contains(&EMMA.to_owned()),
        "so is its reciprocal"
    );
    Ok(())
}

#[test]
fn records_stay_searchable_over_a_restart_and_a_rebuild() -> Result<(), BoxError> {
    let fixture = Fixture::new()?;
    let server = fixture.server()?;
    fixture.seed(&server)?;
    fixture.semantic(&server)?;
    fixture.text(&server, "sandworm")?;
    fixture.backlinks(&server, DUNE)?;
    let before = fixture.counts(&server)?;
    assert_eq!(before[3], 0, "no record is stale");
    drop(server);

    let server = fixture.server()?;
    assert_eq!(fixture.counts(&server)?, before, "nothing was dropped on restart");
    assert_eq!(fixture.text(&server, "sandworm")?, [DUNE]);
    assert_eq!(fixture.backlinks(&server, DUNE)?, [PLAIN]);
    assert_eq!(fixture.counts(&server)?, before);

    let report = fixture.ok(&server, "query_index_rebuild", json!({"index": "all"}))?;
    assert_eq!(report["text"]["removed"], json!(0), "{report}");
    assert_eq!(fixture.counts(&server)?, before);
    assert_eq!(fixture.text(&server, "matchmaking")?, [EMMA]);
    assert_eq!(fixture.backlinks(&server, EMMA)?, [DUNE]);
    assert!(fixture.semantic(&server)?.contains(&EMMA.to_owned()));
    Ok(())
}

#[test]
fn a_rebuild_into_new_indexes_takes_in_every_record() -> Result<(), BoxError> {
    let fixture = Fixture::new()?;
    let server = fixture.server()?;
    fixture.seed(&server)?;
    drop(server);
    for derived in ["index", "graph"] {
        let path = fixture.vault.state.path().join(derived);
        if path.is_dir() {
            std::fs::remove_dir_all(path)?;
        }
    }
    std::fs::remove_file(fixture.vault.state.path().join("vectors.db"))?;

    let server = fixture.server()?;
    fixture.ok(&server, "query_index_rebuild", json!({"index": "all"}))?;

    assert_eq!(fixture.text(&server, "sandworm")?, [DUNE]);
    assert_eq!(fixture.backlinks(&server, EMMA)?, [DUNE]);
    assert!(fixture.semantic(&server)?.contains(&DUNE.to_owned()));
    Ok(())
}

#[test]
fn a_deleted_or_moved_record_leaves_every_index_and_arrives_at_its_new_path() -> Result<(), BoxError> {
    let fixture = Fixture::new()?;
    let server = fixture.server()?;
    fixture.seed(&server)?;
    fixture.semantic(&server)?;

    let moved = "memory/reading/arrakis.md";
    fixture.ok(&server, "fs_move_file", json!({"source": DUNE, "destination": moved}))?;
    assert_eq!(fixture.text(&server, "sandworm")?, [moved]);
    let semantic = fixture.semantic(&server)?;
    assert!(
        semantic.contains(&moved.to_owned()) && !semantic.contains(&DUNE.to_owned()),
        "{semantic:?}"
    );
    assert_eq!(fixture.backlinks(&server, EMMA)?, [moved]);

    fixture.ok(&server, "fs_delete_file", json!({"path": moved}))?;
    assert_eq!(fixture.text(&server, "sandworm")?, Vec::<String>::new());
    assert!(!fixture.semantic(&server)?.contains(&moved.to_owned()));
    assert_eq!(fixture.backlinks(&server, EMMA)?, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_folder_of_records_leaves_every_index_and_arrives_when_it_is_moved() -> Result<(), BoxError> {
    let fixture = Fixture::new()?;
    let server = fixture.server()?;
    fixture.seed(&server)?;
    fixture.semantic(&server)?;
    // The files the fixture wrote straight to disk are indexed by the first text query.
    fixture.text(&server, "sandworm")?;
    let before = fixture.counts(&server)?;

    let moved = "memory/reading/stack/emma.md";
    fixture.ok(
        &server,
        "fs_move_file",
        json!({"source": "memory/reading/shelf", "destination": "memory/reading/stack"}),
    )?;
    // Status is asked first, so what the move itself did to the indexes is seen before a query catches them up.
    let status = fixture.counts(&server)?;
    assert_eq!(status[0], before[0], "the folder's documents moved with it: {status:?}");
    assert_eq!(status[3], 0, "{status:?}");
    let semantic = fixture.semantic(&server)?;
    assert!(
        semantic.contains(&moved.to_owned()) && !semantic.contains(&EMMA.to_owned()),
        "{semantic:?}"
    );
    assert_eq!(fixture.text(&server, "matchmaking")?, [moved]);

    // The folder exists only for its records, so it goes with the last of them.
    fixture.ok(&server, "fs_delete_file", json!({"path": moved}))?;
    let status = fixture.counts(&server)?;
    assert_eq!(status[0], before[0] - 1, "{status:?}");
    assert_eq!(status[3], 0, "{status:?}");
    assert!(!fixture.semantic(&server)?.contains(&moved.to_owned()));
    let graph = fixture.ok(&server, "query_graph", json!({"operation": "neighbours", "from": DUNE}))?;
    assert!(!paths(&graph, "nodes").contains(&moved.to_owned()), "{graph}");
    Ok(())
}

#[test]
fn a_record_written_by_another_server_is_found_by_the_next_query() -> Result<(), BoxError> {
    let fixture = Fixture::new()?;
    // The first server has already looked for bases and indexed the vault before the second writes.
    let first = fixture.server()?;
    assert_eq!(fixture.text(&first, "sandworm")?, Vec::<String>::new());
    fixture.backlinks(&first, PLAIN)?;
    let second = fixture.server()?;
    fixture.seed(&second)?;

    assert_eq!(fixture.text(&first, "sandworm")?, [DUNE]);
    assert_eq!(fixture.backlinks(&first, EMMA)?, [DUNE]);
    let blended = fixture.ok(&first, "query_blended", json!({"query": "matchmaking"}))?;
    assert!(paths(&blended, "hits").contains(&EMMA.to_owned()), "{blended}");

    fixture.ok(&second, "fs_delete_file", json!({"path": DUNE}))?;
    assert_eq!(fixture.text(&first, "sandworm")?, Vec::<String>::new());
    assert_eq!(fixture.backlinks(&first, EMMA)?, Vec::<String>::new());
    Ok(())
}

/// What every index holds of the two records, after a rebuild of all three.
fn assert_kept(fixture: &Fixture, server: &ContextOsServer, before: [u64; 4]) -> Result<(), BoxError> {
    assert_eq!(fixture.text(server, "sandworm")?, [DUNE], "before the rebuild");
    assert_eq!(fixture.backlinks(server, EMMA)?, [DUNE], "before the rebuild");
    fixture.ok(server, "query_index_rebuild", json!({"index": "all"}))?;
    assert_eq!(fixture.text(server, "sandworm")?, [DUNE]);
    assert_eq!(fixture.text(server, "matchmaking")?, [EMMA]);
    assert_eq!(fixture.backlinks(server, EMMA)?, [DUNE]);
    assert_eq!(fixture.backlinks(server, DUNE)?, [PLAIN]);
    assert_eq!(fixture.counts(server)?, before);
    Ok(())
}

#[test]
fn an_unreadable_database_leaves_the_indexes_as_they_were() -> Result<(), BoxError> {
    let fixture = Fixture::new()?;
    let server = fixture.server()?;
    fixture.seed(&server)?;
    fixture.semantic(&server)?;
    fixture.text(&server, "sandworm")?;
    fixture.backlinks(&server, DUNE)?;
    let before = fixture.counts(&server)?;
    let database = fixture.database()?;
    let kept = std::fs::read(&database)?;

    std::fs::write(&database, b"this is not a database, and never was one")?;
    assert_kept(&fixture, &server, before)?;
    // A semantic hit needs the text of its chunk, which cannot be read, so it is left out rather than failing.
    let found = fixture.ok(&server, "query_semantic", json!({"query": "sandworm", "limit": 50}))?;
    assert!(!paths(&found, "hits").contains(&DUNE.to_owned()), "{found}");

    std::fs::remove_file(&database)?;
    assert_kept(&fixture, &server, before)?;
    drop(server);
    let server = fixture.server()?;
    assert_kept(&fixture, &server, before)?;

    std::fs::write(&database, kept)?;
    assert!(
        fixture.semantic(&server)?.contains(&DUNE.to_owned()),
        "and it is served again"
    );
    Ok(())
}

#[test]
fn an_unusable_declaration_leaves_the_indexes_as_they_were() -> Result<(), BoxError> {
    let fixture = Fixture::new()?;
    let server = fixture.server()?;
    fixture.seed(&server)?;
    fixture.semantic(&server)?;
    fixture.text(&server, "sandworm")?;
    fixture.backlinks(&server, DUNE)?;
    let template = fixture.vault.file("templates/reading.md")?;

    std::fs::remove_file(fixture.vault.path("templates/reading.md"))?;
    fixture.ok(&server, "query_index_rebuild", json!({"index": "all"}))?;
    assert_eq!(fixture.text(&server, "sandworm")?, [DUNE]);
    assert_eq!(fixture.backlinks(&server, EMMA)?, [DUNE]);

    fixture.vault.put("templates/reading.md", &template)?;
    fixture.vault.put("memory/reading.base", "filters: [unclosed\n")?;
    drop(server);
    let server = fixture.server()?;
    fixture.ok(&server, "query_index_rebuild", json!({"index": "all"}))?;
    assert_eq!(
        fixture.text(&server, "sandworm")?,
        [DUNE],
        "no folder is known for the base"
    );
    assert_eq!(fixture.backlinks(&server, EMMA)?, [DUNE]);
    Ok(())
}

#[test]
fn a_record_with_a_file_at_its_path_is_indexed_once_from_the_record() -> Result<(), BoxError> {
    let fixture = Fixture::new()?;
    let server = fixture.server()?;
    fixture.seed(&server)?;
    fixture
        .vault
        .put(DUNE, "---\ntitle: Shadow\n---\nshadowword [[topics/plain]]\n")?;

    fixture.ok(&server, "query_index_rebuild", json!({"index": "all"}))?;

    assert_eq!(fixture.text(&server, "sandworm")?, [DUNE]);
    assert_eq!(fixture.text(&server, "shadowword")?, Vec::<String>::new());
    assert_eq!(fixture.backlinks(&server, EMMA)?, [DUNE]);
    let found = fixture.ok(&server, "query_text", json!({"query": "sandworm"}))?;
    let hits = found["hits"].as_array().ok_or("no hits")?;
    assert_eq!(
        hits.iter().filter(|hit| hit["path"] == json!(DUNE)).count(),
        1,
        "{found}"
    );
    assert!(fixture.semantic(&server)?.contains(&DUNE.to_owned()));
    Ok(())
}

#[test]
fn search_exclusions_apply_to_records() -> Result<(), BoxError> {
    let fixture = Fixture::new()?;
    let server = fixture.server_excluding(vec!["memory/reading/shelf".to_owned()])?;
    fixture.seed(&server)?;

    fixture.ok(&server, "query_index_rebuild", json!({"index": "all"}))?;

    assert_eq!(fixture.text(&server, "matchmaking")?, Vec::<String>::new());
    assert!(!fixture.semantic(&server)?.contains(&EMMA.to_owned()));
    // An excluded note is still a file a link reaches, and so is an excluded record.
    let out = fixture.ok(&server, "links_read", json!({"path": DUNE}))?;
    assert_eq!(paths_of(&out, "outgoing", "resolved"), [EMMA], "{out}");
    let graph = fixture.ok(&server, "query_graph", json!({"operation": "neighbours", "from": DUNE}))?;
    assert!(paths(&graph, "nodes").contains(&EMMA.to_owned()), "{graph}");
    Ok(())
}

#[test]
fn a_listed_record_resource_reports_its_size() -> Result<(), BoxError> {
    let fixture = Fixture::new()?;
    let server = fixture.server()?;
    fixture.seed(&server)?;
    let info = fixture.ok(&server, "fs_get_file_info", json!({"path": DUNE}))?;

    let listed = fixture.runtime.block_on(async {
        let (server_transport, client_transport) = tokio::io::duplex(65536);
        let server = server.clone();
        let handle = tokio::spawn(async move {
            server.serve(server_transport).await?.waiting().await?;
            Ok::<(), BoxError>(())
        });
        let mut client = ().serve(client_transport).await?;
        let listed = client.list_resources(None).await?;
        client.close().await?;
        handle.await??;
        Ok::<_, BoxError>(listed)
    })?;

    let record = listed
        .resources
        .iter()
        .find(|resource| resource.uri.ends_with("memory/reading/dune.md"))
        .ok_or("the record is not listed")?;
    assert_eq!(record.size, info["size"].as_u64(), "{record:?}");
    Ok(())
}

use serde_json::json;

use super::*;
use crate::{BaseSidecar, BaseSidecarPatch};

const T0: &str = "2026-12-29T10:00:00+11:00";
const T1: &str = "2026-12-29T10:05:00+11:00";

/// A fixture is always a JSON object literal; anything else yields an empty map, which the calling test's own
/// assertions then fail on.
fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn sidecar_with(extra: Value) -> Map<String, Value> {
    let mut document = object(json!({
        "key_prefix": "A",
        "key_format": "{key_prefix}-{key_id}",
        "key_prefixes": {"A": 4, "D": 2},
        "last_create": T0,
        "last_update": T0,
    }));
    document.extend(object(extra));
    document
}

fn assert_malformed(extra: &Value, named: &str) {
    let error = BaseSidecar::try_from(&sidecar_with(extra.clone())).err();
    assert!(error.is_some(), "{extra} should be malformed, but it parsed");
    if let Some(error) = error {
        assert_eq!(error.code(), "format/base-sidecar", "{extra}: {error}");
        assert!(
            error.to_string().contains(named),
            "the message for {extra} should name {named}, got: {error}"
        );
    }
}

#[test]
fn a_sidecar_declaring_no_store_keeps_its_records_in_notes_alone() -> Result<(), BaseSidecarError> {
    let storage = BaseSidecar::try_from(&sidecar_with(json!({})))?.storage();

    assert_eq!(storage.primary(), RecordStore::Notes);
    assert_eq!(storage.secondary(), None);
    assert!(!storage.uses_sqlite());
    Ok(())
}

#[test]
fn every_pairing_of_two_different_stores_is_read() -> Result<(), BaseSidecarError> {
    let cases = [
        (json!({"primary": "notes"}), RecordStore::Notes, None),
        (
            json!({"primary": "notes", "secondary": "none"}),
            RecordStore::Notes,
            None,
        ),
        (
            json!({"primary": "notes", "secondary": "sqlite"}),
            RecordStore::Notes,
            Some(RecordStore::Sqlite),
        ),
        (
            json!({"secondary": "sqlite"}),
            RecordStore::Notes,
            Some(RecordStore::Sqlite),
        ),
        (json!({"primary": "sqlite"}), RecordStore::Sqlite, None),
        (
            json!({"primary": "sqlite", "secondary": "none"}),
            RecordStore::Sqlite,
            None,
        ),
        (
            json!({"primary": "sqlite", "secondary": "notes"}),
            RecordStore::Sqlite,
            Some(RecordStore::Notes),
        ),
    ];
    for (mut extra, primary, secondary) in cases {
        if let Value::Object(extra) = &mut extra {
            extra.insert("template".to_owned(), json!("[[templates/reading]]"));
        }
        let storage = BaseSidecar::try_from(&sidecar_with(extra.clone()))?.storage();
        assert_eq!(
            (storage.primary(), storage.secondary()),
            (primary, secondary),
            "{extra}"
        );
    }
    Ok(())
}

#[test]
fn an_unknown_store_is_malformed_and_never_read_as_notes() {
    for value in [
        json!("postgres"),
        json!("SQLite"),
        json!("none"),
        json!(""),
        json!(null),
        json!(1),
    ] {
        assert_malformed(&json!({"primary": value, "template": "[[t]]"}), "primary");
    }
    for value in [
        json!("postgres"),
        json!("None"),
        json!(""),
        json!(null),
        json!(["notes"]),
    ] {
        assert_malformed(&json!({"secondary": value, "template": "[[t]]"}), "secondary");
    }
}

#[test]
fn a_secondary_equal_to_the_primary_is_malformed() {
    assert_malformed(&json!({"secondary": "notes"}), "secondary");
    assert_malformed(
        &json!({"primary": "sqlite", "secondary": "sqlite", "template": "[[t]]"}),
        "secondary",
    );
}

#[test]
fn sqlite_as_either_store_needs_one_template_for_every_series() {
    for stores in [json!({"primary": "sqlite"}), json!({"secondary": "sqlite"})] {
        assert_malformed(&stores, "template");

        let mut several = object(stores.clone());
        several.insert("template".to_owned(), json!(["[[a]]", "[[b]]"]));
        assert_malformed(&Value::Object(several), "template");

        let mut one_series_only = object(stores);
        one_series_only.insert("series_templates".to_owned(), json!({"D": "[[d]]"}));
        assert_malformed(&Value::Object(one_series_only), "template");
    }
}

#[test]
fn the_declaration_survives_an_advance_and_a_touch_and_no_patch_writes_it() -> Result<(), BaseSidecarError> {
    let declared = json!({"primary": "sqlite", "secondary": "notes", "template": "[[templates/reading]]"});
    let sidecar = BaseSidecar::try_from(&sidecar_with(declared))?;

    for rewritten in [sidecar.advance(None, T1)?, sidecar.touch(T1)] {
        assert_eq!(rewritten.storage(), sidecar.storage());
        assert_eq!(rewritten.storage().primary(), RecordStore::Sqlite);
        let BaseSidecarPatch(patch) = BaseSidecarPatch::from(&rewritten);
        assert!(!patch.contains_key("primary") && !patch.contains_key("secondary"));
    }
    Ok(())
}

fn listed(primary: &str) -> Map<String, Value> {
    let mut frontmatter = Map::new();
    for (key, value) in [
        ("key_prefix", serde_json::json!("A")),
        ("key_format", serde_json::json!("{key_prefix}-{key_id}")),
        ("key_prefixes", serde_json::json!(["A", "D"])),
        ("primary", serde_json::json!(primary)),
        ("template", serde_json::json!("[[templates/task]]")),
        ("series_templates", serde_json::json!({"D": "[[templates/decision]]"})),
        ("last_create", serde_json::json!("t0")),
        ("last_update", serde_json::json!("t0")),
    ] {
        frontmatter.insert(key.to_owned(), value);
    }
    frontmatter
}

#[test]
fn a_sqlite_base_may_list_its_prefixes_and_keeps_the_list_as_written() -> Result<(), BaseSidecarError> {
    let sidecar = BaseSidecar::try_from(&listed("sqlite"))?;

    let prefixes: Vec<&str> = sidecar.series().iter().map(crate::KeySeries::prefix).collect();
    assert_eq!(prefixes, ["A", "D"]);
    assert_eq!(sidecar.key_after(Some("D"), 41)?.as_deref(), Some("D-042"));
    assert_eq!(sidecar.key_after(None, 0)?.as_deref(), Some("A-001"));
    let crate::BaseSidecarPatch(patch) = crate::BaseSidecarPatch::from(&sidecar.touch("t1"));
    assert!(!patch.contains_key("key_prefixes"), "{patch:?}");
    Ok(())
}

#[test]
fn a_notes_base_still_needs_a_counter_for_each_prefix() {
    let refused = BaseSidecar::try_from(&listed("notes")).err();

    assert_eq!(
        refused,
        Some(BaseSidecarError::WrongFieldType { field: "key_prefixes" })
    );
}

#[test]
fn the_formatted_key_ignores_the_sidecars_own_counter() -> Result<(), BaseSidecarError> {
    let mut frontmatter = listed("sqlite");
    frontmatter.insert("key_prefixes".to_owned(), serde_json::json!({"A": 90, "D": 0}));

    assert_eq!(
        BaseSidecar::try_from(&frontmatter)?.key_after(None, 2)?.as_deref(),
        Some("A-003")
    );
    Ok(())
}

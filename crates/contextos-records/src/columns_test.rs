use serde_json::json;

use super::*;

/// A fixture is always a JSON object literal; anything else yields an empty map, which the calling test's own
/// assertions then fail on.
fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn declared(columns: Value) -> Result<RecordColumns, RecordColumnsError> {
    let mut template = object(json!({"type": "reading", "state": "next"}));
    template.insert("columns".to_owned(), columns);
    RecordColumns::try_from(&template)
}

fn every_type() -> Result<RecordColumns, RecordColumnsError> {
    declared(json!({
        "state": {"type": "text", "required": true},
        "count": {"type": "integer"},
        "ratio": {"type": "number"},
        "open": {"type": "boolean"},
        "due": {"type": "date"},
        "seen_at": {"type": "datetime"},
        "depends_on": {"type": "list"},
    }))
}

#[test]
fn columns_are_read_in_order_with_their_type_and_are_optional_unless_required() -> Result<(), RecordColumnsError> {
    let columns = every_type()?;
    let read: Vec<_> = columns
        .columns()
        .iter()
        .map(|column| (column.name(), column.column_type(), column.required()))
        .collect();
    assert_eq!(
        read,
        [
            ("state", ColumnType::Text, true),
            ("count", ColumnType::Integer, false),
            ("ratio", ColumnType::Number, false),
            ("open", ColumnType::Boolean, false),
            ("due", ColumnType::Date, false),
            ("seen_at", ColumnType::DateTime, false),
            ("depends_on", ColumnType::List, false),
        ]
    );
    Ok(())
}

#[test]
fn a_template_with_no_columns_map_is_refused_rather_than_inferred_from_its_other_fields() {
    let template = object(json!({"type": "reading", "state": "next"}));
    assert_eq!(RecordColumns::try_from(&template), Err(RecordColumnsError::Missing));
}

#[test]
fn an_unusable_declaration_is_a_format_error() {
    let many: Map<String, Value> = (0..=MAX_COLUMNS)
        .map(|index| (format!("c{index}"), json!({"type": "text"})))
        .collect();
    let cases = [
        json!(null),
        json!(["state"]),
        json!({}),
        Value::Object(many),
        json!({"": {"type": "text"}}),
        json!({"1st": {"type": "text"}}),
        json!({"a b": {"type": "text"}}),
        json!({"a\"; DROP TABLE records; --": {"type": "text"}}),
        json!({"a".repeat(MAX_COLUMN_NAME_LEN + 1): {"type": "text"}}),
        json!({"id": {"type": "text"}}),
        json!({"Title": {"type": "text"}}),
        json!({"state": {"type": "text"}, "State": {"type": "text"}}),
        json!({"state": "text"}),
        json!({"state": {}}),
        json!({"state": {"type": "varchar"}}),
        json!({"state": {"type": "text", "required": "yes"}}),
        json!({"state": {"type": "text", "default": "next"}}),
    ];
    for case in cases {
        let error = declared(case.clone()).err();
        assert_eq!(error.map(|error| error.code()), Some("format/record-columns"), "{case}");
    }
}

#[test]
fn a_record_with_standard_fields_and_a_right_value_in_every_column_fits() -> Result<(), RecordColumnsError> {
    every_type()?.check(&object(json!({
        "id": "A-001", "title": "One", "status": "new", "tags": ["x"],
        "state": "next", "count": 3, "ratio": 0.5, "open": true, "due": "2026-12-29",
        "seen_at": "2026-12-29T10:00:00+11:00", "depends_on": ["[[a-002]]"],
    })))?;
    every_type()?.check(&object(json!({"state": "next", "ratio": 2, "due": null})))
}

#[test]
fn a_record_that_does_not_fit_names_the_field_and_never_its_value() -> Result<(), RecordColumnsError> {
    let cases = [
        (json!({"state": "next", "secret-extra": "hunter2"}), "secret-extra"),
        (json!({"count": 3}), "state"),
        (json!({"state": null}), "state"),
        (json!({"state": 7}), "state"),
        (json!({"state": "next", "count": 1.5}), "count"),
        (json!({"state": "next", "count": u64::MAX}), "count"),
        (json!({"state": "next", "ratio": "hunter2"}), "ratio"),
        (json!({"state": "next", "ratio": u64::MAX}), "ratio"),
        (json!({"state": "next", "tags": "hunter2"}), "tags"),
        (json!({"state": "next", "open": "true"}), "open"),
        (json!({"state": "next", "due": "2026-02-30"}), "due"),
        (json!({"state": "next", "seen_at": "2026-12-29T10:00:00"}), "seen_at"),
        (json!({"state": "next", "depends_on": "hunter2"}), "depends_on"),
        (json!({"state": "next", "depends_on": ["a", 1]}), "depends_on"),
    ];
    let columns = every_type()?;
    for (record, field) in cases {
        let error = columns.check(&object(record.clone())).err();
        assert!(error.is_some(), "{record} should not fit");
        if let Some(error) = error {
            assert_eq!(error.code(), "io/record-field", "{record}");
            assert!(error.to_string().contains(field), "{record}: {error}");
            assert!(!error.to_string().contains("hunter2"), "{error}");
        }
    }
    Ok(())
}

#[test]
fn fields_are_arranged_standard_first_then_declared_by_name_whatever_order_they_came_in()
-> Result<(), RecordColumnsError> {
    let columns = declared(json!({"zeta": {"type": "text"}, "alpha": {"type": "text"}}))?;
    let given = object(json!({"zeta": "z", "base": "b", "alpha": "a", "title": "t", "id": "1", "status": null}));

    let arranged = columns.arrange(&given);

    let names: Vec<&str> = arranged.keys().map(String::as_str).collect();
    assert_eq!(names, ["id", "title", "base", "alpha", "zeta"]);
    Ok(())
}

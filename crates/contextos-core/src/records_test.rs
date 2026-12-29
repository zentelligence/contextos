use super::*;

fn folder(includes_subfolders: bool) -> UnreadableRecords {
    UnreadableRecords::Folder {
        path: "memory/reading".to_owned(),
        includes_subfolders,
    }
}

#[test]
fn an_unreadable_folder_may_hold_the_notes_in_it_and_nothing_else() {
    let area = folder(false);
    assert!(area.may_hold("memory/reading/dune.md"));
    assert!(!area.may_hold("memory/reading/shelf/emma.md"));
    assert!(!area.may_hold("memory/readings/dune.md"));
    assert!(!area.may_hold("memory/reading.md"));
    assert!(!area.may_hold("memory/reading/index.md"));
    assert!(!area.may_hold("memory/reading/cover.png"));
}

#[test]
fn an_unreadable_folder_with_its_subfolders_may_hold_the_notes_below_it() {
    assert!(folder(true).may_hold("memory/reading/shelf/emma.md"));
}

#[test]
fn records_of_an_unknown_folder_may_be_any_note() {
    assert!(UnreadableRecords::Anywhere.may_hold("topics/plain.md"));
    assert!(!UnreadableRecords::Anywhere.may_hold("topics/index.md"));
    assert!(!UnreadableRecords::Anywhere.may_hold("memory/reading.base"));
}

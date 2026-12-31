use time::macros::datetime;

use super::*;

fn id(at: OffsetDateTime, base: &str) -> BaseId {
    BaseId::from(NewBaseId { base, at })
}

#[test]
fn an_id_is_derived_from_the_base_and_the_moment_alone() {
    let at = datetime!(2026-12-29 10:00:00 +11:00);

    let derived = id(at, "memory/a.base");

    assert_eq!(derived, id(at, "memory/a.base"));
    assert_ne!(derived, id(at, "memory/b.base"));
    assert_ne!(derived, id(datetime!(2026-12-29 10:00:01 +11:00), "memory/a.base"));
    assert_eq!(BaseId::try_from(derived.as_ref()), Ok(derived.clone()));
}

/// The clock tells the time in the machine's own zone, which is no part of when a base was registered.
#[test]
fn an_id_does_not_depend_on_the_time_zone_the_moment_is_told_in() {
    let sydney = datetime!(2026-12-29 10:00:00 +11:00);
    let utc = datetime!(2026-12-28 23:00:00 UTC);
    assert_eq!(sydney, utc);

    assert_eq!(id(sydney, "memory/a.base"), id(utc, "memory/a.base"));
}

#[test]
fn only_plain_hexadecimal_of_the_right_length_is_an_id() {
    let valid = "0123456789abcdef0123456789abcdef";
    assert!(BaseId::try_from(valid).is_ok());
    for hostile in [
        "",
        "..",
        "../../../../etc/passwd",
        "0123456789abcdef0123456789abcde",
        "0123456789abcdef0123456789abcdef0",
        "0123456789ABCDEF0123456789abcdef",
        "0123456789abcdef/123456789abcdef",
        "0123456789abcdef\\123456789abcdef",
        "0123456789abcdef:123456789abcdef",
        "0123456789abcdef0123456789abcde\0",
    ] {
        assert_eq!(BaseId::try_from(hostile), Err(InvalidBaseId), "{hostile:?}");
    }
}

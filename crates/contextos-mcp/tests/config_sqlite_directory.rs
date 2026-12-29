//! `[[vault]] sqlite_directory`: where a vault keeps its database, apart from everything that may be deleted.

use contextos_mcp::Config;

#[test]
fn a_sqlite_directory_is_configurable_and_resolved_apart_from_the_state_directory()
-> Result<(), Box<dyn std::error::Error>> {
    let vault = tempfile::tempdir()?;
    let source = format!(
        "[[vault]]\npath = {:?}\nstate_directory = \"state\"\nsqlite_directory = \"data\"\n",
        vault.path()
    );

    let config = Config::try_from(source.as_str())?;

    assert_eq!(config.vaults[0].sqlite_directory, Some("data".into()));
    Ok(())
}

#[test]
fn a_sqlite_directory_inside_the_state_directory_or_shared_by_two_vaults_is_a_configuration_error()
-> Result<(), Box<dyn std::error::Error>> {
    let one = tempfile::tempdir()?;
    let two = tempfile::tempdir()?;
    let shared = tempfile::tempdir()?;
    let inside = format!(
        "[[vault]]\npath = {:?}\nstate_directory = \"state\"\nsqlite_directory = \"state/data\"\n",
        one.path()
    );
    let twice = format!(
        "[[vault]]\nname = \"one\"\npath = {:?}\nsqlite_directory = {:?}\n\
         [[vault]]\nname = \"two\"\npath = {:?}\nsqlite_directory = {:?}\n",
        one.path(),
        shared.path(),
        two.path(),
        shared.path()
    );

    for source in [inside, twice] {
        let refused = Config::try_from(source.as_str()).err().ok_or("accepted")?;
        assert_eq!(refused.code(), "config/sqlite-directory", "{refused}");
    }
    Ok(())
}

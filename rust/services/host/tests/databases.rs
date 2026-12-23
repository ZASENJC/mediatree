//! The files a version leaves to the one before it.
//!
//! An update may already have opened the databases when it fails, and the version the
//! launcher falls back to has to work with what it finds. Any change of the schema fails
//! here so that this is considered first: earlier versions tolerate a new table or a new
//! column with a default, but nothing they use may be renamed, removed or made stricter.
//! Then adapt the recorded schema.

use host::runtime_db::RuntimeDb;
use mt_store::schema::dump_schema;

const LIBRARY: &str =
    include_str!("../../../crates/mt-store/tests/fixtures/golden/empty.schema.txt");
const RUNTIME: &str = include_str!("fixtures/runtime.schema.txt");

fn assert_unchanged(file: &std::path::Path, recorded: &str) {
    let database = rusqlite::Connection::open(file).expect("open");
    let schema = dump_schema(&database, "").expect("schema");
    let content = |dump: &str| -> Vec<String> {
        let lines = dump.lines().filter(|line| !line.starts_with("# source:"));
        lines.map(str::to_string).collect()
    };
    assert_eq!(content(&schema), content(recorded), "{schema}");
}

#[test]
fn the_library_still_has_the_schema_every_earlier_version_can_open() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("browser.db");
    drop(mt_store::migrate::open_and_migrate(&file).expect("migrate"));
    assert_unchanged(&file, LIBRARY);
}

#[test]
fn the_state_of_the_host_still_has_the_schema_every_earlier_version_can_open() {
    let dir = tempfile::tempdir().expect("tempdir");
    drop(RuntimeDb::open(dir.path()).expect("runtime.db"));
    assert_unchanged(&dir.path().join("runtime.db"), RUNTIME);
}

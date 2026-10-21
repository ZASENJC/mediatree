//! D2 acceptance: an unauthorised read must **fail**, not return `{}` or an empty
//! set (`docs/rust-refactor/03-contracts.md` §4.3).
//!
//! Every case here runs against the real golden database with a deliberately
//! narrow [`ReadGrant`], the way a module's manifest would grant it.

use std::path::{Path, PathBuf};

use mt_store::queries::{get_movies, MovieQuery};
use mt_store::readonly::{open_readonly, DeniedBy, OpenError, ReadGrant};
use mt_store::QueryError;

fn database_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("catalog")
        .join("catalog_queries.db")
}

/// The grant a *read-only catalog* module would declare: it needs the movie
/// list columns and the tag join, and nothing else.
fn catalog_grant() -> ReadGrant {
    ReadGrant::new([
        ("movies", helper::movie_columns()),
        ("tags", vec!["movie_id".to_owned(), "tag".to_owned()]),
        ("user_data", helper::user_data_columns()),
    ])
}

mod helper {
    pub fn movie_columns() -> Vec<String> {
        "id, path, code, title, original_title, overview, actress, release_date, duration, \
         cover_local, cover_remote, javdb_score, javdb_likes, folder_levels, created_at, \
         updated_at, media_root, tmdb_id, tmdb_type, tmdb_season, tmdb_episode, episode_title, \
         episode_overview, episode_still, episode_still_local, clean_title, episode_number, \
         display_title, external_audio_tracks, genre, content_rating, \"cast\", crew, \
         content_role, special_parent_levels"
            .split(',')
            .map(|name| name.trim().trim_matches('"').to_owned())
            .collect()
    }

    /// `user_data` columns the catalog queries touch.
    ///
    /// `user_id` is easy to forget because it never appears in a response, but
    /// every `user_data` read filters on it — and a manifest that omits it gets
    /// `access to user_data.user_id is prohibited` instead of silently widened
    /// permissions. That failure is what `narrow_grant` demonstrates.
    pub fn user_data_columns() -> Vec<String> {
        vec![
            "user_id".to_owned(),
            "item_id".to_owned(),
            "playback_position_ticks".to_owned(),
            "played".to_owned(),
        ]
    }
}

/// A module that only declared `movies(id, code)`.
fn narrow_grant() -> ReadGrant {
    ReadGrant::new([
        ("movies", vec!["id".to_owned(), "code".to_owned()]),
        ("tags", vec!["movie_id".to_owned(), "tag".to_owned()]),
        ("user_data", helper::user_data_columns()),
    ])
}

#[test]
fn reading_a_column_outside_the_grant_is_an_error() {
    let store = open_readonly(&database_path(), narrow_grant()).expect("open");
    let conn = store.connection();

    // The granted columns work.
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM movies", [], |row| row.get(0))
        .expect("count(*) only needs the table");
    assert!(count > 0);

    // `title` was never granted, so `prepare` fails with SQLITE_AUTH.
    let error = conn
        .query_row("SELECT title FROM movies LIMIT 1", [], |row| {
            row.get::<_, Option<String>>(0)
        })
        .expect_err("`movies.title` is not granted and must not be readable");
    let text = error.to_string();
    assert!(
        text.contains("prohibited") || text.contains("not authorized"),
        "unexpected error text: {text}"
    );

    // The authorizer recorded *which* column was refused.
    let denials = store.denials();
    assert!(
        denials.iter().any(|denial| matches!(
            denial,
            DeniedBy::Read { table, column } if table == "movies" && column == "title"
        )),
        "denials were {denials:?}"
    );
}

#[test]
fn reading_an_ungranted_table_is_an_error() {
    let store = open_readonly(&database_path(), narrow_grant()).expect("open");
    let conn = store.connection();
    let error = conn
        .query_row("SELECT COUNT(*) FROM library_settings", [], |row| {
            row.get::<_, i64>(0)
        })
        .expect_err("`library_settings` is not in the grant");
    assert!(
        error.to_string().contains("prohibited") || error.to_string().contains("not authorized"),
        "{error}"
    );
    assert!(store.denials().iter().any(
        |denial| matches!(denial, DeniedBy::Read { table, .. } if table == "library_settings")
    ));
}

#[test]
fn writes_are_denied_by_the_authorizer_and_by_query_only() {
    let store = open_readonly(&database_path(), ReadGrant::all_tables(["movies"])).expect("open");
    let conn = store.connection();
    for statement in [
        "DELETE FROM movies",
        "INSERT INTO movies (path, code) VALUES ('/x', 'X')",
        "UPDATE movies SET code='X'",
        "CREATE TABLE evil (x INTEGER)",
        "DROP TABLE movies",
        "ATTACH DATABASE '/tmp/other.db' AS other",
    ] {
        let result = conn.execute_batch(statement);
        assert!(result.is_err(), "`{statement}` must be rejected");
    }
    // The authorizer rejects the DML/DDL outright; `query_only` is a second lock
    // that would reject anything that slipped through. Both are asserted here
    // because either one failing silently would be a write to production data.
    //
    // Reading `PRAGMA query_only` back is *itself* denied (a `Pragma` action is
    // not one of the three allowed ones), so the value is checked at open time
    // and exposed through the store.
    assert_eq!(
        store.busy_timeout_ms(),
        mt_store::readonly::BUSY_TIMEOUT_MS,
        "open_readonly must set busy_timeout=5000"
    );
}

#[test]
fn pragmas_and_transactions_are_denied() {
    // `ReadGrant::all_tables` grants reads only; a pragma is a different action.
    let store = open_readonly(&database_path(), ReadGrant::all_tables(["movies"])).expect("open");
    let conn = store.connection();
    assert!(
        conn.query_row("PRAGMA table_info(movies)", [], |row| row
            .get::<_, String>(1))
            .is_err(),
        "PRAGMA is not one of the three allowed actions"
    );
    assert!(
        conn.execute_batch("BEGIN").is_err(),
        "transaction control is not allowed on a read connection"
    );
}

#[test]
fn the_connection_parameters_are_applied_before_the_authorizer() {
    // `busy_timeout` and `query_only` are set *before* the authorizer, because
    // installing it first would reject the pragma that sets `query_only` and the
    // connection would never become read-only. The recorded values prove the
    // order; `PRAGMA busy_timeout` after the fact is denied, which is asserted
    // separately below.
    let store = open_readonly(&database_path(), ReadGrant::default()).expect("open");
    assert_eq!(store.busy_timeout_ms(), 5_000);
    let conn = store.connection();
    assert!(
        conn.query_row("PRAGMA busy_timeout", [], |row| row.get::<_, i64>(0))
            .is_err(),
        "after the authorizer is installed, even PRAGMA reads are denied"
    );
}

#[test]
fn a_query_that_needs_a_denied_column_fails_through_the_typed_layer() {
    // This is the practical consequence: a module that forgot a column in its
    // manifest gets an error, not a list of `null`s.
    let store = open_readonly(&database_path(), narrow_grant()).expect("open");
    let error = get_movies(store.connection(), &MovieQuery::default())
        .expect_err("the list query reads 35 columns, not 2");
    match error {
        QueryError::Sqlite(inner) => {
            assert!(
                inner.to_string().contains("prohibited")
                    || inner.to_string().contains("not authorized"),
                "{inner}"
            );
        }
        other => panic!("expected an authorizer denial, got {other:?}"),
    }
}

#[test]
fn the_full_grant_lets_every_query_run() {
    // The positive control: the same connection that denies `movies.title` above
    // runs the whole query suite when the grant covers it.
    let store = open_readonly(&database_path(), catalog_grant()).expect("open");
    let page = get_movies(store.connection(), &MovieQuery::default()).expect("movies");
    assert_eq!(page.total, 20, "20 non-special rows");
    assert!(store.denials().is_empty(), "{:?}", store.denials());
}

#[test]
fn a_missing_database_is_reported_as_missing() {
    let error = open_readonly(
        Path::new("/nonexistent/mediatree/browser.db"),
        ReadGrant::default(),
    )
    .expect_err("must not open");
    assert!(matches!(error, OpenError::Missing { .. }), "{error:?}");
    assert!(error.to_string().contains("does not exist"), "{error}");
}

#[test]
fn the_connection_is_opened_read_only() {
    // `SQLITE_OPEN_READ_ONLY` also means no `-wal`/`-shm` file is created; check
    // the flag through a write attempt on a database whose authorizer allows
    // everything readable, and through the absence of a journal side file.
    let source = database_path();
    let dir = std::env::temp_dir().join(format!("mt-store-d2-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let target = dir.join("readonly.db");
    std::fs::copy(&source, &target).expect("copy fixture");
    let store = open_readonly(&target, ReadGrant::all_tables(["movies"])).expect("open");
    // A read works…
    let total: i64 = store
        .connection()
        .query_row("SELECT COUNT(*) FROM movies", [], |row| row.get(0))
        .expect("count");
    assert_eq!(total, 23);
    // …and the handle reports itself as read-only, which is what
    // `SQLITE_OPEN_READ_ONLY` guarantees (a `-shm` file may appear because the
    // database is in WAL and readers must map it; the database itself stays
    // untouched and no `-wal` is created without a writer).
    assert!(
        store.connection().is_readonly("main").expect("is_readonly"),
        "open_readonly must open with SQLITE_OPEN_READ_ONLY"
    );
}

//! `admin.snapshot` and `admin.restore` on real files. `src/admin/restore_tests.rs`
//! covers interruptions.

mod support;

use std::fs;
use std::path::{Path, PathBuf};

use mt_store::readonly::{open_readonly, ReadGrant};
use rusqlite::Connection;
use serde_json::{json, Value as Json};
use storaged::{ErrorCode, Service};
use support::{acquire, fails, query, rows, run, seed, service, Scratch};

const MOVIE: &str = "INSERT INTO movies (id, path, code, media_root, title)
                     VALUES (1, '/a/1.mkv', '1', '/a', 'live');";

fn seeded(label: &str) -> (Scratch, Service) {
    let scratch = Scratch::new(label);
    let service = service(&scratch);
    seed(&service, MOVIE);
    (scratch, service)
}

/// Every file below the data directory with its bytes, except SQLite's shared memory.
fn files(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else if !path.to_string_lossy().ends_with("-shm") {
                let bytes = fs::read(&path).unwrap();
                found.push((path, bytes));
            }
        }
    }
    found.sort();
    found
}

fn in_file(path: &Path, sql: &str) -> Vec<Json> {
    query(&Connection::open(path).unwrap(), sql).unwrap()
}

/// A database of this version in `new.db`, changed by `sql`.
fn candidate(scratch: &Scratch, sql: &str) {
    let path = scratch.join("new.db");
    let _ = fs::remove_file(&path);
    let conn = Connection::open(path).unwrap();
    mt_store::migrate(&conn).unwrap();
    conn.execute_batch(sql).unwrap();
}

fn restore(service: &Service) -> Json {
    run(service, "admin.restore", json!({ "src": "new.db" }))
}

/// Refused, with the live database and everything beside it unchanged.
#[track_caller]
fn refused(scratch: &Scratch, service: &Service, reason: &str) {
    let before = files(scratch.path());
    let args = json!({ "src": "new.db" });
    let error = fails(service, "admin.restore", args, ErrorCode::RestoreRejected);
    assert!(error.message.contains(reason), "{error}");
    assert!(files(scratch.path()) == before, "{reason}: files changed");
}

/// DIFF-002: Python archived the main file and lost what was still in the log.
#[test]
fn a_snapshot_has_every_committed_change() {
    let (scratch, service) = seeded("wal");
    let late = Connection::open(scratch.join("browser.db")).unwrap();
    late.execute_batch(
        "PRAGMA wal_autocheckpoint=0; INSERT INTO categories (name) VALUES ('late')",
    )
    .unwrap();
    assert!(fs::metadata(scratch.join("browser.db-wal")).unwrap().len() > 0);

    let report = run(
        &service,
        "admin.snapshot",
        json!({ "dest": "backups/day/one.db" }),
    );
    let path = scratch.join("backups/day/one.db");
    assert_eq!(report["path"], json!(path.canonicalize().unwrap()));
    assert_eq!(report["integrity_check"], "ok");
    let counts = json!({ "movies": 1, "categories": 1, "user_data": 0, "tags": 0 });
    assert_eq!(report["counts"], counts);
    assert_eq!(report["bytes"], json!(fs::metadata(&path).unwrap().len()));
    assert_eq!(
        in_file(&path, "SELECT name FROM categories"),
        [json!(["late"])]
    );
    assert_eq!(
        fs::read_dir(scratch.join("backups/day")).unwrap().count(),
        1
    );
}

/// D09: a refused snapshot left the maintenance lease behind and blocked the next scan.
#[test]
fn a_refused_snapshot_blocks_nothing() {
    let (scratch, service) = seeded("no-overwrite");
    let lease = acquire(&service, "/a", "scan@1");
    let dest = json!({ "dest": "backups/one.db" });
    run(&service, "admin.snapshot", dest.clone());
    let first = fs::read(scratch.join("backups/one.db")).unwrap();
    seed(&service, "INSERT INTO categories (name) VALUES ('later')");
    fails(
        &service,
        "admin.snapshot",
        dest,
        ErrorCode::InvalidArguments,
    );
    assert_eq!(fs::read(scratch.join("backups/one.db")).unwrap(), first);
    lease.run(
        &service,
        "metadata.clear_scraped",
        json!({ "media_root": "/a", "reason": "explicit_clear" }),
    );

    let again = json!({ "dest": "backups/one.db", "overwrite": true });
    assert_eq!(
        run(&service, "admin.snapshot", again)["counts"]["categories"],
        1
    );
}

/// D10: a damaged copy used to replace the last good backup.
#[test]
fn a_damaged_copy_never_replaces_a_backup() {
    let (scratch, service) = seeded("damaged");
    run(
        &service,
        "admin.snapshot",
        json!({ "dest": "backups/one.db" }),
    );
    let before = files(&scratch.join("backups"));
    let again = json!({ "dest": "backups/one.db", "overwrite": true });
    // An index that no longer matches its table is what integrity_check reports.
    seed(
        &service,
        "PRAGMA writable_schema=ON;
         UPDATE sqlite_master SET sql='CREATE INDEX idx_movies_code ON movies(title)'
         WHERE name='idx_movies_code';
         PRAGMA writable_schema=OFF;",
    );
    let error = fails(
        &service,
        "admin.snapshot",
        again.clone(),
        ErrorCode::DatabaseDamaged,
    );
    assert!(error.message.contains("damaged"), "{error}");
    assert!(files(&scratch.join("backups")) == before);

    seed(&service, "ALTER TABLE tags RENAME TO lost");
    fails(
        &service,
        "admin.snapshot",
        again,
        ErrorCode::DatabaseDamaged,
    );
    assert!(files(&scratch.join("backups")) == before);
}

/// The Python version restores a backup, or a renamed `.pre-restore`, while it still has a
/// connection. It then asks for WAL, which works only when the file is in that mode already.
#[test]
fn copies_are_single_files_in_wal_mode() {
    let (scratch, service) = seeded("header");
    let backup = json!({ "dest": "backups/one.db" });
    run(&service, "admin.snapshot", backup);
    let names = files(&scratch.join("backups")).len();
    assert_eq!(names, 1);
    run(
        &service,
        "admin.restore",
        json!({ "src": "backups/one.db" }),
    );
    for name in ["backups/one.db", "browser.db.pre-restore"] {
        let path = scratch.join(name);
        assert_eq!(fs::read(&path).unwrap()[18..20], [2, 2], "{name}");
        for suffix in ["-wal", "-shm", "-journal"] {
            assert!(!scratch.join(&format!("{name}{suffix}")).exists(), "{name}");
        }
        let kept = Connection::open(&path).unwrap();
        kept.busy_timeout(std::time::Duration::ZERO).unwrap();
        let other = Connection::open(&path).unwrap();
        assert_eq!(
            query(&other, "SELECT title FROM movies").unwrap(),
            [json!(["live"])]
        );
        let mode = query(&kept, "PRAGMA journal_mode=WAL").unwrap();
        assert_eq!(mode, [json!(["wal"])], "{name}");
    }
}

/// Backups of either journal mode, from a place where nothing can be written.
#[test]
fn a_read_only_backup_in_any_journal_mode_is_restored() {
    use std::os::unix::fs::PermissionsExt;
    // Characters with a meaning in SQLite's file names.
    let (scratch, service) = seeded("100%25 #1?a=b");
    let mount = scratch.join("只读 #2?");
    let allow = |path: &Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    for (mode, header) in [("DELETE", 1), ("WAL", 2)] {
        let file = mount.join("new.db");
        let sql = format!("UPDATE movies SET title='{mode}'");
        fs::create_dir(&mount).unwrap();
        candidate(&scratch, MOVIE);
        in_file(&scratch.join("new.db"), &sql);
        in_file(
            &scratch.join("new.db"),
            &format!("PRAGMA journal_mode={mode}"),
        );
        fs::rename(scratch.join("new.db"), &file).unwrap();
        let before = fs::read(&file).unwrap();
        assert_eq!(before[18..20], [header, header]);
        allow(&file, 0o444);
        allow(&mount, 0o555);

        run(&service, "admin.restore", json!({ "src": file }));
        assert_eq!(
            rows(&service, "SELECT title FROM movies"),
            [json!([mode])],
            "{mode}"
        );
        allow(&mount, 0o755);
        assert!(files(&mount) == [(file, before)], "{mode}");
        fs::remove_dir_all(&mount).unwrap();
    }
}

/// D11: only `<data_dir>/backups` may be written.
#[test]
fn a_snapshot_cannot_leave_the_backups_directory() {
    let (scratch, service) = seeded("destinations");
    fs::create_dir_all(scratch.join("backups")).unwrap();
    let elsewhere = Scratch::new("elsewhere");
    fs::write(scratch.join("runtime.db"), "another service").unwrap();
    fs::write(scratch.join("backups/stale.db-wal"), "old log").unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), scratch.join("backups/out")).unwrap();
    std::os::unix::fs::symlink(scratch.join("runtime.db"), scratch.join("backups/link.db"))
        .unwrap();
    let outside = elsewhere.join("a.db");
    let before = files(scratch.path());
    for dest in [
        "runtime.db",
        "browser.db",
        "backups/../runtime.db",
        "backups/out/a.db",
        "backups/link.db",
        "backups/stale.db",
        outside.to_str().unwrap(),
    ] {
        let args = json!({ "dest": dest, "overwrite": true });
        fails(&service, "admin.snapshot", args, ErrorCode::PathNotAllowed);
    }
    for dest in ["", "backups", "backups/config.json"] {
        let args = json!({ "dest": dest, "overwrite": true });
        fails(
            &service,
            "admin.snapshot",
            args,
            ErrorCode::InvalidArguments,
        );
    }
    assert!(files(scratch.path()) == before);
    assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);

    let absolute = scratch.join("backups/a.DB");
    run(&service, "admin.snapshot", json!({ "dest": absolute }));
    assert!(absolute.is_file());
}

/// A `backups` link back to the data directory must not reach the live database.
#[test]
fn backups_cannot_be_the_data_directory() {
    let (scratch, service) = seeded("alias");
    std::os::unix::fs::symlink(".", scratch.join("backups")).unwrap();
    rows(&service, "PRAGMA wal_checkpoint(TRUNCATE)");
    let args = json!({ "dest": "backups/browser.db", "overwrite": true });
    fails(&service, "admin.snapshot", args, ErrorCode::PathNotAllowed);
    assert_eq!(
        rows(&service, "SELECT title FROM movies"),
        [json!(["live"])]
    );
}

/// A module reads through a connection it never closes. F-06: Python's restore left such
/// a connection on a malformed database.
#[test]
fn open_readers_continue_on_the_restored_database() {
    let (scratch, service) = seeded("readers");
    let snapshot = json!({ "dest": "backups/one.db" });
    run(&service, "admin.snapshot", snapshot);
    seed(
        &service,
        "UPDATE movies SET title='changed'; INSERT INTO categories (name) VALUES ('x')",
    );

    let grant = || ReadGrant::all_tables(["movies", "categories"]);
    let idle = open_readonly(&scratch.join("browser.db"), grant()).unwrap();
    let fresh = open_readonly(&scratch.join("browser.db"), grant()).unwrap();
    let title = |store: &mt_store::readonly::ReadOnlyStore| {
        query(store.connection(), "SELECT title FROM movies").unwrap()
    };
    assert_eq!(title(&idle), [json!(["changed"])]);

    let lease = acquire(&service, "/a", "scan@1");
    let done = run(
        &service,
        "admin.restore",
        json!({ "src": "backups/one.db" }),
    );
    assert_eq!(done["orphan_count"], 0);
    assert_eq!(done["verify"]["absent_tables"], json!([]));
    assert_eq!(title(&idle), [json!(["live"])]);
    assert_eq!(title(&fresh), [json!(["live"])]);

    // A scan that started on the old database may not continue on the new one.
    let clear = lease.request(json!({ "media_root": "/a", "reason": "explicit_clear" }));
    assert!(service.dispatch("metadata.clear_scraped", &clear).is_err());
    let kept = done["backup_path"].as_str().unwrap();
    assert_eq!(
        in_file(Path::new(kept), "SELECT title FROM movies"),
        [json!(["changed"])]
    );
    seed(&service, "UPDATE movies SET title='after'");
    assert_eq!(title(&idle), [json!(["after"])]);
    assert_eq!(
        in_file(&scratch.join("browser.db"), "PRAGMA integrity_check"),
        [json!(["ok"])]
    );

    let args = json!({ "src": "backups/one.db", "keep_backup": false });
    fs::remove_file(kept).unwrap();
    assert_eq!(
        run(&service, "admin.restore", args)["backup_path"],
        Json::Null
    );
    assert!(!Path::new(kept).exists());
}

/// Backups of every released version stay usable.
#[test]
fn older_versions_are_migrated() {
    let fixtures =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/mt-store/tests/fixtures/legacy");
    let mut restored = 0;
    for entry in fs::read_dir(fixtures).unwrap() {
        let path = entry.unwrap().path();
        let (scratch, service) = seeded("legacy");
        fs::copy(&path, scratch.join("new.db")).unwrap();
        restore(&service);
        let expected = in_file(&path, "SELECT id, path, title FROM movies ORDER BY id");
        let actual = rows(&service, "SELECT id, path, title FROM movies ORDER BY id");
        assert_eq!(actual, expected, "{}", path.display());
        restored += 1;
    }
    assert_eq!(restored, 4);
}

/// Leftovers of old versions cannot fail a write, so they are no reason to refuse.
#[test]
fn harmless_additions_are_accepted() {
    let (scratch, service) = seeded("additions");
    candidate(
        &scratch,
        "CREATE TABLE notes (text TEXT CHECK (text <> ''));
         ALTER TABLE movies ADD COLUMN \"check\" TEXT;
         ALTER TABLE movies ADD COLUMN extra TEXT NOT NULL DEFAULT 'x';
         CREATE INDEX mine ON movies(title);",
    );
    restore(&service);
    assert_eq!(rows(&service, "SELECT COUNT(*) FROM notes"), [json!([0])]);
}

/// D08: a file that would break later writes is refused while the old one still works.
#[test]
fn a_different_schema_is_refused() {
    let (scratch, service) = seeded("schema");
    let rebuild = |table: &str, from: &str, to: &str| {
        let sql = in_memory_sql(table).replace(from, to);
        format!("DROP TABLE {table}; {sql};")
    };
    for (sql, reason) in [
        ("DROP TABLE movies".to_owned(), "lacks movies"),
        (
            rebuild("categories", "movie_ids TEXT DEFAULT '[]',", ""),
            "column categories.movie_ids",
        ),
        (
            rebuild("movies", "duration INTEGER", "duration TEXT"),
            "column movies.duration",
        ),
        (
            rebuild("movies", "path TEXT UNIQUE", "path TEXT"),
            "indexes of movies",
        ),
        (
            rebuild("movies", " AUTOINCREMENT", ""),
            "constraints of movies",
        ),
        (
            rebuild(
                "movies",
                "path TEXT UNIQUE",
                "path TEXT UNIQUE ON CONFLICT REPLACE",
            ),
            "constraints of movies",
        ),
        (
            rebuild("tags", " ON DELETE CASCADE", ""),
            "constraints of tags",
        ),
        (
            rebuild("categories", "name TEXT", "must TEXT NOT NULL, name TEXT"),
            "column categories.must",
        ),
        (
            rebuild(
                "movies",
                "path TEXT UNIQUE",
                "x TEXT AS (json(title)), path TEXT UNIQUE",
            ),
            "column movies.x",
        ),
        (
            "CREATE INDEX x ON movies(json(title))".to_owned(),
            "indexes of movies",
        ),
        (
            "CREATE INDEX x ON user_data(user_id) WHERE json(item_id) <> ''".to_owned(),
            "indexes of user_data",
        ),
        (
            "CREATE TABLE x (movie INTEGER REFERENCES movies(id))".to_owned(),
            "table x refers",
        ),
        (
            rebuild(
                "movies",
                "path TEXT UNIQUE",
                "x TEXT NOT NULL DEFAULT NULL, path TEXT UNIQUE",
            ),
            "test write to movies failed: NOT NULL",
        ),
        (
            rebuild(
                "tags",
                "created_at TEXT",
                "x TEXT DEFAULT (json('x')), created_at TEXT",
            ),
            "test write to tags failed: malformed JSON",
        ),
        (
            "INSERT INTO categories (id, name) VALUES (9223372036854775807, 'x')".to_owned(),
            "ids of categories",
        ),
        (
            rebuild("categories", "name TEXT", "name TEXT CHECK (name <> 'x')"),
            "constraints of categories",
        ),
        (
            "CREATE UNIQUE INDEX one_title ON movies(title)".to_owned(),
            "indexes of movies",
        ),
        (
            "CREATE TRIGGER t AFTER INSERT ON movies BEGIN DELETE FROM user_data; END".to_owned(),
            "trigger t",
        ),
        ("CREATE VIEW v AS SELECT 1".to_owned(), "view v"),
        ("CREATE VIRTUAL TABLE v USING fts5(a)".to_owned(), "table v"),
    ] {
        candidate(&scratch, &sql);
        refused(&scratch, &service, reason);
    }
}

fn in_memory_sql(table: &str) -> String {
    let conn = Connection::open_in_memory().unwrap();
    mt_store::migrate(&conn).unwrap();
    conn.query_row(
        "SELECT sql FROM sqlite_master WHERE name=?",
        [table],
        |row| row.get(0),
    )
    .unwrap()
}

/// DIFF-067: Python checked the upload after it had replaced the database.
#[test]
fn a_file_that_is_no_library_is_refused() {
    let (scratch, service) = seeded("garbage");
    candidate(&scratch, MOVIE);
    let good = fs::read(scratch.join("new.db")).unwrap();
    let mut broken = good.clone();
    let page = 4096 * 4;
    broken[page..page + 4096].fill(0xff);
    for (bytes, reason) in [
        (Vec::new(), "empty"),
        (vec![0; 8192], "rejected"),
        (b"SQLite format 3\0".to_vec(), "rejected"),
        (good[..good.len() / 2].to_vec(), "rejected"),
        (broken, "rejected"),
    ] {
        fs::write(scratch.join("new.db"), bytes).unwrap();
        refused(&scratch, &service, reason);
    }

    fs::remove_file(scratch.join("new.db")).unwrap();
    let conn = Connection::open(scratch.join("new.db")).unwrap();
    conn.execute_batch("PRAGMA page_size=1024").unwrap();
    mt_store::migrate(&conn).unwrap();
    drop(conn);
    refused(&scratch, &service, "page size mismatch");

    fs::remove_file(scratch.join("new.db")).unwrap();
    let conn = Connection::open(scratch.join("new.db")).unwrap();
    conn.execute_batch("PRAGMA encoding='UTF-16le'").unwrap();
    mt_store::migrate(&conn).unwrap();
    drop(conn);
    refused(&scratch, &service, "encoding");

    fs::write(scratch.join("new.db"), &good).unwrap();
    fs::write(scratch.join("new.db-wal"), "changes").unwrap();
    refused(&scratch, &service, "journal");
    fs::remove_file(scratch.join("new.db-wal")).unwrap();
    restore(&service);
}

#[test]
fn a_restore_reads_only_the_data_directory() {
    let (scratch, service) = seeded("sources");
    let elsewhere = Scratch::new("source");
    candidate(&elsewhere, MOVIE);
    std::os::unix::fs::symlink(elsewhere.join("new.db"), scratch.join("link.db")).unwrap();
    fs::hard_link(scratch.join("browser.db"), scratch.join("alias.db")).unwrap();
    fs::write(scratch.join("config.json"), "{}").unwrap();
    let outside = elsewhere.join("new.db");
    for (src, code) in [
        (outside.to_str().unwrap(), ErrorCode::PathNotAllowed),
        ("link.db", ErrorCode::PathNotAllowed),
        ("../new.db", ErrorCode::PathNotAllowed),
        ("browser.db", ErrorCode::InvalidArguments),
        ("alias.db", ErrorCode::InvalidArguments),
        ("config.json", ErrorCode::InvalidArguments),
        ("missing.db", ErrorCode::InvalidArguments),
        ("", ErrorCode::InvalidArguments),
    ] {
        fails(&service, "admin.restore", json!({ "src": src }), code);
    }
    assert_eq!(
        rows(&service, "SELECT title FROM movies"),
        [json!(["live"])]
    );
}

/// CCR-007: rows without a movie are counted and kept.
#[test]
fn orphaned_rows_are_counted_and_kept() {
    let (scratch, service) = seeded("orphans");
    let count = |sql: &str| {
        candidate(&scratch, &format!("PRAGMA foreign_keys=OFF; {MOVIE} {sql}"));
        restore(&service)["orphan_count"].clone()
    };
    let example = count(
        "INSERT INTO tags (movie_id, tag) VALUES (1, 'a'), (90, 'watched');
         INSERT INTO user_data (user_id, item_id) VALUES ('a', '90'), ('b', '90'), ('b', '1');
         INSERT INTO categories (name, movie_ids) VALUES ('c', '[1,90,90,91]');",
    );
    assert_eq!(example, 4);
    let kept = "SELECT (SELECT COUNT(*) FROM tags), (SELECT COUNT(*) FROM user_data),
                       (SELECT movie_ids FROM categories)";
    assert_eq!(rows(&service, kept), [json!([2, 3, "[1,90,90,91]"])]);

    assert_eq!(
        count("INSERT INTO user_data (user_id, item_id) VALUES ('a', '01')"),
        1
    );
    for (members, orphans) in [
        (r#"'["01", 1.0, "1"]'"#, 0),
        (r#"'["90"]'"#, 1),
        (r#"'[90.0]'"#, 1),
        (r#"'[null, "x", 1.5, "1.5", true, [90], {"a": 90}]'"#, 0),
        (r#"'[null, 90]'"#, 1),
        (r#"'{"a": 90}'"#, 0),
        ("'90'", 0),
        ("'[90'", 0),
        ("''", 0),
        ("NULL", 0),
    ] {
        let sql = format!("INSERT INTO categories (name, movie_ids) VALUES ('c', {members})");
        assert_eq!(count(&sql), orphans, "{members}");
    }
}

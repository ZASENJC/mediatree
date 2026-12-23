//! Interrupts a restore at every step, once by failing there and once by continuing from
//! the files as a crash would leave them.

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use storage_api::{CmdRequest, ErrorCode, RestoreRequest, StoragedError};
use tempfile::TempDir;

use super::beside;
use super::restore::Step;
use crate::{Service, ServiceConfig, Writer};

pub(super) const STEPS: [Step; 5] = [
    Step::Verified,
    Step::Saved,
    Step::Copying,
    Step::Replaced,
    Step::Committed,
];

pub(super) struct Library {
    pub dir: TempDir,
    pub service: Service,
}

impl Library {
    /// A library whose last progress is only in the write-ahead log, an older
    /// `.pre-restore`, and a candidate large enough to be copied in several steps.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let candidate = Writer::open(dir.path().join("new.db"), dir.path()).unwrap();
        fill(&candidate, "new");
        drop(candidate);
        let service = open(dir.path()).unwrap();
        fill(service.writer(), "old");
        fs::write(dir.path().join("browser.db.pre-restore"), "earlier").unwrap();
        Self { dir, service }
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("browser.db")
    }

    fn earlier_backup(&self) -> Vec<u8> {
        fs::read(beside(&self.path(), ".pre-restore")).unwrap()
    }
}

pub(super) fn open(dir: &Path) -> Result<Service, StoragedError> {
    let writer = Writer::open(dir.join("browser.db"), dir)?;
    Service::new(writer, ServiceConfig::default())
}

fn fill(writer: &Writer, name: &str) {
    let sql = format!(
        "INSERT INTO movies (id, path, code, title) VALUES (1, '/m/{name}.mkv', 'A', '{name}');
         INSERT INTO user_data (user_id, item_id, playback_position_ticks, is_favorite)
         VALUES ('default', '1', 777, 1);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 800)
         INSERT INTO categories (name) SELECT '{name}' || hex(zeroblob(1500)) FROM n;"
    );
    execute(writer, &sql).unwrap();
}

pub(super) fn execute(writer: &Writer, sql: &str) -> Result<(), StoragedError> {
    writer.inspect(|conn| conn.execute_batch(sql).map_err(StoragedError::sqlite))
}

/// Which library a file holds. Panics unless it holds one of them completely.
pub(super) fn holds(path: &Path) -> String {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let text = |sql: &str| {
        conn.query_row(sql, [], |row| row.get::<_, String>(0))
            .unwrap()
    };
    assert_eq!(text("PRAGMA integrity_check"), "ok");
    let title = text("SELECT title FROM movies");
    let rest = text(
        "SELECT json_array((SELECT COUNT(*) FROM categories), substr(min(name), 1, 3),
                substr(max(name), 1, 3), (SELECT playback_position_ticks FROM user_data))
         FROM categories",
    );
    assert_eq!(rest, json!([800, title, title, 777]).to_string());
    title
}

pub(super) fn request(keep_backup: bool) -> RestoreRequest {
    RestoreRequest {
        src: "new.db".to_owned(),
        keep_backup,
    }
}

pub(super) fn stop() -> StoragedError {
    StoragedError::new(ErrorCode::Io, "stopped by the test")
}

pub(super) fn copy_files(from: &Path, to: &Path) {
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
    }
}

pub(super) fn no_leftovers(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        assert!(!name.contains(".restore-"), "{name} was left behind");
    }
}

/// D01, D02: whatever moment the process dies, the next start has one whole library.
#[test]
fn a_crash_at_any_step_leaves_one_whole_library() {
    for keep in [true, false] {
        let library = Library::new();
        let crashes = RefCell::new(Vec::new());
        let crash = |step| {
            let files = tempfile::tempdir().unwrap();
            copy_files(library.dir.path(), files.path());
            crashes.borrow_mut().push((step, files));
            Ok(())
        };
        library
            .service
            .restore_step_by_step(&request(keep), &crash)
            .unwrap();

        let crashes = crashes.into_inner();
        assert!(STEPS
            .iter()
            .all(|step| crashes.iter().any(|(at, _)| at == step)));
        for (step, files) in crashes {
            let live = files.path().join("browser.db");
            let expected = if step == Step::Committed {
                "new"
            } else {
                "old"
            };
            let restarted = open(files.path()).unwrap();
            assert_eq!(holds(&live), expected, "{step:?}, keep_backup={keep}");
            no_leftovers(files.path());
            // Another start must not take back what was written since.
            execute(restarted.writer(), "UPDATE movies SET code='later'").unwrap();
            drop(restarted);
            let again = open(files.path()).unwrap();
            let code = again.writer().inspect(|conn| {
                conn.query_row("SELECT code FROM movies", [], |row| row.get::<_, String>(0))
                    .map_err(StoragedError::sqlite)
            });
            assert_eq!(code.unwrap(), "later", "{step:?}");
        }
    }
}

/// D02: a failure at any step puts the old library back into service at once.
#[test]
fn a_failure_at_any_step_keeps_the_old_library() {
    for keep in [true, false] {
        for failing in [Step::Verified, Step::Saved, Step::Copying, Step::Replaced] {
            let library = Library::new();
            let fail = |step| if step == failing { Err(stop()) } else { Ok(()) };
            let error = library
                .service
                .restore_step_by_step(&request(keep), &fail)
                .unwrap_err();
            assert_eq!(error.message, "stopped by the test", "{failing:?}");
            assert_eq!(holds(&library.path()), "old", "{failing:?}");
            assert_eq!(library.earlier_backup(), b"earlier", "{failing:?}");
            no_leftovers(library.dir.path());
            execute(library.service.writer(), "UPDATE movies SET code='B'").unwrap();
            library.service.restore_report(&request(keep)).unwrap();
            assert_eq!(holds(&library.path()), "new", "{failing:?}");
        }
    }
}

/// D01: the kept copy has the progress that was still in the log, although a reader held
/// an older snapshot the whole time.
#[test]
fn the_replaced_library_is_kept_completely() {
    let library = Library::new();
    let reader =
        Connection::open_with_flags(library.path(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let progress = "SELECT playback_position_ticks FROM user_data";
    let read = || {
        reader
            .query_row(progress, [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    reader.execute_batch("BEGIN").unwrap();
    assert_eq!(read(), 777);
    execute(
        library.service.writer(),
        "UPDATE user_data SET playback_position_ticks=888",
    )
    .unwrap();

    let report = library.service.restore_report(&request(true)).unwrap();
    let kept = Connection::open(report.backup_path.unwrap()).unwrap();
    assert_eq!(
        kept.query_row(progress, [], |row| row.get::<_, i64>(0))
            .unwrap(),
        888
    );
    // The reader still sees what it started with, and the new library afterwards.
    assert_eq!(read(), 777);
    let title = || {
        reader.query_row("SELECT title FROM movies", [], |row| {
            row.get::<_, String>(0)
        })
    };
    assert_eq!(title().unwrap(), "old");
    reader.execute_batch("COMMIT").unwrap();
    assert_eq!(title().unwrap(), "new");
}

/// D03: a write confirmed while the candidate is prepared would vanish with the swap.
#[test]
fn no_write_is_confirmed_while_a_restore_runs() {
    let library = Library::new();
    let save = || {
        let args = json!({ "movie_id": 1, "position": 5.0, "duration": 100.0 });
        library.service.dispatch(
            "user_state.save_progress_with_watched",
            &CmdRequest::unfenced(args),
        )
    };
    let checked = Cell::new(0);
    let during = |_| {
        let snapshot = json!({ "dest": "backups/a.db" });
        let snapshot = library
            .service
            .dispatch("admin.snapshot", &CmdRequest::unfenced(snapshot));
        let second = library.service.restore_report(&request(true)).map(|_| ());
        for refused in [save().map(|_| ()), snapshot.map(|_| ()), second] {
            let refused = refused.unwrap_err();
            assert_eq!(refused.code, ErrorCode::MaintenanceInProgress);
            assert_eq!(refused.status(), 409);
        }
        checked.set(checked.get() + 1);
        Ok(())
    };
    library
        .service
        .restore_step_by_step(&request(false), &during)
        .unwrap();
    assert!(checked.get() >= STEPS.len());
    save().unwrap();
}

/// Later writes would be lost: the next start puts the old library back.
#[test]
fn a_panic_halfway_closes_the_writer() {
    let library = Library::new();
    let panics = |step| {
        assert_ne!(step, Step::Replaced, "raised by the test");
        Ok(())
    };
    let restore = || {
        library
            .service
            .restore_step_by_step(&request(true), &panics)
    };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(restore)).unwrap_err();
    assert!(library.service.writer().needs_restart());
    let Library { dir, service } = library;
    drop(service);
    let _service = open(dir.path()).unwrap();
    assert_eq!(holds(&dir.path().join("browser.db")), "old");
}

/// If even the old library cannot be put back, nothing may write until the next start
/// has done it.
#[test]
fn a_failed_undo_closes_the_writer_until_the_next_start() {
    let library = Library::new();
    let undo = beside(&library.path(), ".restore-undo");
    let saved = library.dir.path().join("saved");
    let damage = |step| {
        if step != Step::Replaced {
            return Ok(());
        }
        fs::rename(&undo, &saved).unwrap();
        fs::write(&undo, [7; 8192]).unwrap();
        Err(stop())
    };
    let error = library
        .service
        .restore_step_by_step(&request(true), &damage)
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Io);
    assert!(library.service.writer().needs_restart());
    let write = execute(library.service.writer(), "UPDATE movies SET code='lost'");
    assert_eq!(write.unwrap_err().code, ErrorCode::MaintenanceInProgress);

    let Library { dir, service } = library;
    drop(service);
    assert!(
        open(dir.path()).is_err(),
        "a damaged undo image is not applied"
    );
    fs::rename(&saved, &undo).unwrap();
    let _service = open(dir.path()).unwrap();
    assert_eq!(holds(&dir.path().join("browser.db")), "old");
    no_leftovers(dir.path());
}

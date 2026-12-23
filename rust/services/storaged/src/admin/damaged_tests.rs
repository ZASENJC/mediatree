//! Restores over databases that are damaged in different ways, interrupted at every step.

use std::cell::RefCell;
use std::fs;
use std::path::Path;

use rusqlite::{Connection, OpenFlags};
use storage_api::{CmdRequest, ErrorCode, StoragedError};
use tempfile::TempDir;

use super::restore::{finish_interrupted, Step};
use super::restore_tests::{
    copy_files, execute, holds, no_leftovers, open, request, stop, Library, STEPS,
};
use super::{beside, integrity};

const PAGE: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Damage {
    /// One byte in an index: everything can be read, but not everything is right.
    Index,
    /// The table of movies.
    Table,
    /// The list of tables.
    Schema,
    /// The first page.
    Header,
    /// Cut off after a clean stop: with a log SQLite would not notice the size.
    Truncated,
    /// No main file any more, only the log.
    Empty,
    Garbage,
}

const ALL: [Damage; 7] = [
    Damage::Index,
    Damage::Table,
    Damage::Schema,
    Damage::Header,
    Damage::Truncated,
    Damage::Empty,
    Damage::Garbage,
];

impl Damage {
    /// Whether SQLite still opens the file.
    fn opens(self) -> bool {
        matches!(self, Damage::Index | Damage::Table)
    }

    fn apply(self, live: &Path) {
        let page_of = |name: &str| {
            let conn = Connection::open_with_flags(live, OpenFlags::SQLITE_OPEN_READ_ONLY);
            let sql = "SELECT rootpage FROM sqlite_master WHERE name=?";
            let page = conn
                .unwrap()
                .query_row(sql, [name], |row| row.get::<_, u32>(0));
            (page.unwrap() as usize - 1) * PAGE
        };
        let mut bytes = fs::read(live).unwrap();
        match self {
            Damage::Index => {
                let page = page_of("idx_movies_code");
                // The only entry ends the page: the code `A` and the movie's id, which is
                // stored in the type alone.
                bytes[page + PAGE - 1] ^= 1;
            }
            Damage::Table => {
                let page = page_of("movies");
                bytes[page..page + PAGE].fill(0);
            }
            Damage::Schema => bytes[100..108].fill(0),
            Damage::Header => bytes[..PAGE].fill(0),
            Damage::Truncated => {
                bytes.truncate(bytes.len() / 2 + 100);
                fs::remove_file(beside(live, "-wal")).unwrap();
            }
            Damage::Empty => bytes.clear(),
            Damage::Garbage => bytes.fill(0xA5),
        }
        fs::write(live, bytes).unwrap();
    }
}

/// A library as a power cut left it: damaged, with changes that are only in the log.
fn damaged(damage: Damage) -> TempDir {
    let library = Library::new();
    let settle = "PRAGMA wal_checkpoint(TRUNCATE);
                  UPDATE user_data SET playback_position_ticks=888";
    execute(library.service.writer(), settle).unwrap();
    let files = tempfile::tempdir().unwrap();
    copy_files(library.dir.path(), files.path());
    damage.apply(&files.path().join("browser.db"));
    files
}

/// The database and its log. An empty log is the same as none.
fn content(main: &Path) -> (Vec<u8>, Vec<u8>) {
    let log = fs::read(beside(main, "-wal")).unwrap_or_default();
    (fs::read(main).unwrap(), log)
}

/// What is wrong with a library that SQLite opens. Looking at any other may change it.
fn symptom(live: &Path) -> String {
    let conn = Connection::open_with_flags(live, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    integrity(&conn).unwrap_or_else(|error| error.message)
}

fn kept(dir: &Path) -> Vec<String> {
    let names = fs::read_dir(dir).unwrap();
    let names = names.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    names.filter(|name| name.contains(".damaged-")).collect()
}

#[test]
fn a_damaged_library_is_replaced_and_kept_as_it_was() {
    for damage in ALL {
        let dir = damaged(damage);
        let live = dir.path().join("browser.db");
        let service = open(dir.path()).unwrap();
        assert_eq!(service.writer().is_damaged(), !damage.opens(), "{damage:?}");
        assert!(!service.writer().needs_restart(), "{damage:?}");

        for round in 1..=2 {
            let before = RefCell::new((Vec::new(), Vec::new()));
            let look = |step| {
                if step == Step::Verified {
                    before.replace(content(&live));
                }
                Ok(())
            };
            // `keep_backup` is about a healthy database only.
            let report = service
                .restore_step_by_step(&request(round == 1), &look)
                .unwrap();
            assert_eq!(holds(&live), "new", "{damage:?}");
            assert_eq!(report.backup_path, None, "{damage:?}");
            let directory = report.damaged_path.expect("the damaged library is kept");
            assert_eq!(
                content(&Path::new(&directory).join("browser.db")),
                before.into_inner(),
                "{damage:?}"
            );
            assert_eq!(kept(dir.path()).len(), round, "{damage:?}");
            let earlier = fs::read(beside(&live, ".pre-restore")).unwrap();
            assert_eq!(earlier, b"earlier", "{damage:?}");
            no_leftovers(dir.path());

            execute(service.writer(), "UPDATE movies SET code='later'").unwrap();
            if round == 1 {
                // This time while the service has it open.
                Damage::Header.apply(&live);
            }
        }
        drop(service);
        let again = open(dir.path()).unwrap();
        let healthy = again.restore_report(&request(true)).unwrap();
        assert_eq!(healthy.damaged_path, None, "{damage:?}");
        assert_eq!(holds(Path::new(&healthy.backup_path.unwrap())), "new");
    }
}

#[test]
fn only_a_restore_works_on_an_unreadable_library() {
    let dir = damaged(Damage::Header);
    let service = open(dir.path()).unwrap();
    for (name, args) in [
        ("admin.migrate", serde_json::json!({})),
        ("catalog.categories.delete", serde_json::json!({ "id": 1 })),
        (
            "admin.snapshot",
            serde_json::json!({ "dest": "backups/a.db" }),
        ),
    ] {
        let error = service
            .dispatch(name, &CmdRequest::unfenced(args))
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::DatabaseDamaged, "{name}: {error}");
    }
    let refused = execute(service.writer(), "SELECT 1").unwrap_err();
    assert_eq!(
        refused.message,
        "数据库已损坏，暂时无法使用，请在设置里用备份恢复"
    );
}

/// Whatever moment the process dies, the next start has the whole new library or every byte
/// of the damaged one.
#[test]
fn a_crash_at_any_step_leaves_one_of_the_two() {
    for damage in ALL {
        let dir = damaged(damage);
        let live = dir.path().join("browser.db");
        let crashes = RefCell::new(Vec::new());
        let crash = |step| {
            let files = tempfile::tempdir().unwrap();
            copy_directory(dir.path(), files.path());
            crashes.borrow_mut().push((step, files));
            Ok(())
        };
        let service = open(dir.path()).unwrap();
        service
            .restore_step_by_step(&request(true), &crash)
            .unwrap();
        assert_eq!(holds(&live), "new");

        let crashes = crashes.into_inner();
        assert!(STEPS
            .iter()
            .all(|step| crashes.iter().any(|(at, _)| at == step)));
        let original = content(&crashes[0].1.path().join("browser.db"));
        for (step, files) in &crashes {
            let live = files.path().join("browser.db");
            finish_interrupted(&live).unwrap();
            no_leftovers(files.path());
            if *step == Step::Committed {
                open(files.path()).unwrap();
                assert_eq!(holds(&live), "new", "{damage:?}");
                assert_eq!(kept(files.path()).len(), 1, "{damage:?}");
                continue;
            }
            assert!(content(&live) == original, "{damage:?}, {step:?}");
            assert_eq!(kept(files.path()).len(), 0, "{damage:?}, {step:?}");
            let restarted = open(files.path()).unwrap();
            assert_eq!(restarted.writer().is_damaged(), !damage.opens());
            restarted.restore_report(&request(true)).unwrap();
            assert_eq!(holds(&live), "new", "{damage:?}, {step:?}");
        }
    }
}

fn copy_directory(from: &Path, to: &Path) {
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.path().is_dir() {
            fs::create_dir(&to).unwrap();
            copy_directory(&entry.path(), &to);
        } else {
            fs::copy(entry.path(), to).unwrap();
        }
    }
}

#[test]
fn a_failure_at_any_step_puts_the_damaged_library_back() {
    for damage in ALL {
        for failing in [Step::Verified, Step::Saved, Step::Copying, Step::Replaced] {
            let dir = damaged(damage);
            let live = dir.path().join("browser.db");
            let service = open(dir.path()).unwrap();
            let before = if damage.opens() {
                (symptom(&live), Default::default())
            } else {
                (String::new(), content(&live))
            };
            let fail = |step| if step == failing { Err(stop()) } else { Ok(()) };
            let error = service
                .restore_step_by_step(&request(true), &fail)
                .unwrap_err();
            assert_eq!(error.message, "stopped by the test", "{damage:?}");
            assert!(!service.writer().needs_restart(), "{damage:?}, {failing:?}");
            if damage.opens() {
                assert_eq!(symptom(&live), before.0, "{damage:?}, {failing:?}");
            } else {
                assert!(content(&live) == before.1, "{damage:?}, {failing:?}");
            }
            assert_eq!(kept(dir.path()).len(), 0);
            no_leftovers(dir.path());
            service.restore_report(&request(true)).unwrap();
            assert_eq!(holds(&live), "new", "{damage:?}, {failing:?}");
        }
    }
}

/// An unusable backup must not cost the damaged library its place either.
#[test]
fn a_damaged_backup_is_refused_as_before() {
    let dir = damaged(Damage::Table);
    let live = dir.path().join("browser.db");
    let service = open(dir.path()).unwrap();
    let before = symptom(&live);
    Damage::Table.apply(&dir.path().join("new.db"));
    let refused = service.restore_report(&request(true)).unwrap_err();
    assert_eq!(refused.code, ErrorCode::RestoreRejected);
    assert_eq!(symptom(&live), before);
    assert_eq!(kept(dir.path()).len(), 0);
}

/// Half of an undo copy cannot come from a crash. Whoever made it, it must not replace
/// anything.
#[test]
fn an_undo_copy_without_a_database_is_not_applied() {
    let dir = damaged(Damage::Table);
    let live = dir.path().join("browser.db");
    let before = content(&live);
    fs::create_dir(beside(&live, ".restore-undo")).unwrap();
    let error: StoragedError = open(dir.path()).unwrap_err();
    assert_eq!(error.code, ErrorCode::Io);
    assert!(content(&live) == before);
}
/// After a clean start SQLite describes the empty log of any library in the same way, so a
/// reader would go on with the pages it remembers.
#[test]
fn a_reader_does_not_keep_pages_of_the_damaged_library() {
    let dir = damaged(Damage::Index);
    let live = dir.path().join("browser.db");
    drop(open(dir.path()).unwrap());
    let service = open(dir.path()).unwrap();
    let reader = Connection::open_with_flags(&live, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let title = || {
        reader
            .query_row("SELECT title FROM movies", [], |row| {
                row.get::<_, String>(0)
            })
            .unwrap()
    };
    assert_eq!(title(), "old");
    let look = |step| {
        if step == Step::Replaced {
            assert_eq!(title(), "new");
        }
        Ok(())
    };
    service.restore_step_by_step(&request(true), &look).unwrap();
}

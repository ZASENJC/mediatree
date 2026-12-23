//! A damaged library is restored by the real program: next to other processes that read it,
//! killed at any moment, and on a disk without enough room.

mod support;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value as Json};
use storage_api::CmdRequest;
use storaged::ErrorCode;
use support::process::{mounted, on_a_disk, Process};
use support::{run, seed, service, Scratch};

const PAGE: usize = 4096;
const ROUNDS: u64 = 24;

/// A data directory with the library `old`, and with it and the library `new` in `backups`.
fn fill(scratch: &Scratch) {
    for name in ["new", "old"] {
        let service = service(scratch);
        seed(
            &service,
            &format!(
                "INSERT OR REPLACE INTO movies (id, path, code, title)
                 VALUES (1, '/m/{name}.mkv', 'A', '{name}');
                 DELETE FROM categories;
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 800)
                 INSERT INTO categories (name) SELECT '{name}' || hex(randomblob(900)) FROM n;"
            ),
        );
        let dest = format!("backups/{name}.db");
        run(&service, "admin.snapshot", json!({ "dest": dest }));
    }
}

fn damage_header(live: &Path) {
    damage(live, 0, PAGE);
}

/// Writes into the file, as another process or the disk would.
fn damage(live: &Path, start: usize, length: usize) {
    use std::os::unix::fs::FileExt;
    let file = fs::OpenOptions::new().write(true).open(live).unwrap();
    file.write_all_at(&vec![0; length], start as u64).unwrap();
}

fn restore(socket: &Path) -> Option<(u16, Json)> {
    let args = json!({ "args": { "src": "backups/new.db" } });
    Process::call(socket, "backup", "admin.restore", &args)
}

const TITLE: &str = "SELECT title || (SELECT COUNT(*) || substr(min(name), 1, 3) FROM categories) \
                     FROM movies";

fn is_new(live: &Path) -> bool {
    let conn = Connection::open_with_flags(live, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let text = |sql: &str| conn.query_row(sql, [], |row| row.get::<_, String>(0));
    text("PRAGMA integrity_check").as_deref() == Ok("ok")
        && text(TITLE).as_deref() == Ok("new800new")
}

fn damaged_copies(data: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(data)
        .unwrap()
        .map(|entry| entry.unwrap().path());
    let found = entries.filter(|path| path.to_string_lossy().contains(".damaged-"));
    found.collect()
}

/// Another process with a connection like the one every module has.
struct Reader {
    child: Child,
    questions: ChildStdin,
    answers: BufReader<ChildStdout>,
}

impl Reader {
    fn start(live: &Path) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "a_reader", "--ignored", "--nocapture"])
            .env("READ", live)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Self {
            questions: child.stdin.take().unwrap(),
            answers: BufReader::new(child.stdout.take().unwrap()),
            child,
        }
    }

    fn ask(&mut self, sql: &str) -> String {
        writeln!(self.questions, "{sql}").unwrap();
        loop {
            let mut line = String::new();
            assert_ne!(self.answers.read_line(&mut line).unwrap(), 0);
            if let Some(answer) = line.strip_prefix("answer: ") {
                return answer.trim_end().to_owned();
            }
        }
    }

    fn stop(mut self) {
        drop(self.questions);
        self.child.wait().unwrap();
    }
}

#[test]
#[ignore = "run by Reader::start"]
fn a_reader() {
    let live = std::env::var_os("READ").expect("run by Reader::start");
    let conn = Connection::open_with_flags(live, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    println!();
    for sql in std::io::stdin().lines() {
        let sql = sql.unwrap();
        let answer = if sql.starts_with("SELECT") {
            conn.query_row(&sql, [], |row| row.get(0))
        } else {
            conn.execute_batch(&sql).map(|()| String::new())
        };
        let answer = answer.unwrap_or_else(|error| format!("error: {error}"));
        println!("answer: {answer}");
    }
}

/// The modules keep their connections, whether they have read the library before the damage,
/// only after it, or are reading while it is replaced.
#[test]
fn other_processes_see_the_restored_library() {
    let scratch = Scratch::new("readers");
    fill(&scratch);
    let live = scratch.join("browser.db");
    // An empty log and one with changes: SQLite tells readers about them in different ways.
    let cases = ["index", "header", "size"].map(|damaged| [(damaged, false), (damaged, true)]);
    for case @ (damaged, has_log) in cases.into_iter().flatten() {
        let old = scratch.join("backups/old.db");
        for suffix in ["-wal", "-shm"] {
            let _ = fs::remove_file(scratch.join(&format!("browser.db{suffix}")));
        }
        fs::copy(&old, &live).unwrap();
        drop(service(&scratch));
        let process = Process::start(scratch.path());
        if has_log {
            let args = json!({ "movie_id": 1, "position": 5.0, "duration": 100.0 });
            let save = "user_state.save_progress_with_watched";
            let body = json!({ "args": args });
            let (status, reply) =
                Process::call(&process.socket, "user-state", save, &body).unwrap();
            assert_eq!(status, 200, "{reply}");
        }

        let mut before = Reader::start(&live);
        assert_eq!(before.ask(TITLE), "old800old", "{case:?}");
        let mut during = Reader::start(&live);
        // Once is enough: storaged waits five seconds for it before it empties the log.
        if case == ("header", true) {
            during.ask("BEGIN");
        }
        assert_eq!(during.ask(TITLE), "old800old", "{case:?}");
        match damaged {
            "index" => damage(&live, page_of(&old, "idx_movies_code"), PAGE),
            "header" => damage_header(&live),
            _ => fs::File::options()
                .write(true)
                .open(&live)
                .and_then(|file| file.set_len(0))
                .unwrap(),
        }
        let mut after = Reader::start(&live);
        after.ask(TITLE);

        let (status, reply) = restore(&process.socket).unwrap();
        assert_eq!(status, 200, "{case:?}: {reply}");
        assert!(reply["result"]["damaged_path"].is_string(), "{reply}");
        during.ask("ROLLBACK");
        for mut reader in [before, during, after] {
            assert_eq!(reader.ask(TITLE), "new800new", "{case:?}");
            reader.stop();
        }
        process.kill();
        assert!(is_new(&live), "{case:?}");
    }
    assert_eq!(damaged_copies(scratch.path()).len(), 6);
}

fn page_of(database: &Path, name: &str) -> usize {
    let conn = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let sql = "SELECT rootpage FROM sqlite_master WHERE name=?";
    let page: u32 = conn.query_row(sql, [name], |row| row.get(0)).unwrap();
    (page as usize - 1) * PAGE
}

/// After every kill the next start has the new library, with the damaged one beside it, or
/// the damaged one exactly as it was.
#[test]
fn a_kill_at_any_moment_leaves_one_of_the_two() {
    let scratch = Scratch::new("killed");
    fill(&scratch);
    let live = scratch.join("browser.db");
    damage_header(&live);
    let damaged = fs::read(&live).unwrap();
    let undo = scratch.join("browser.db.restore-undo");
    let (mut untouched, mut undone, mut finished) = (0, 0, 0);
    let mut longest = Duration::ZERO;
    for round in 0..=ROUNDS {
        let process = Process::start(scratch.path());
        let socket = process.socket.clone();
        let restoring = std::thread::spawn(move || {
            let begun = std::time::Instant::now();
            restore(&socket).map(|(status, _)| (status, begun.elapsed()))
        });
        if round == 0 {
            // Measures how long an undisturbed one takes.
            let (status, took) = restoring.join().unwrap().unwrap();
            assert_eq!(status, 200);
            longest = took;
            process.kill();
        } else {
            // Every other time the wait begins when the library is about to be replaced.
            while round % 2 == 0 && !undo.is_dir() && !restoring.is_finished() {}
            let share = if round % 2 == 0 { 0.2 } else { 1.0 };
            std::thread::sleep(longest.mul_f64(share * round as f64 / ROUNDS as f64));
            process.kill();
            restoring.join().unwrap();
        }
        let was_halfway = undo.is_dir();
        Process::start(scratch.path()).kill();

        let copies = damaged_copies(scratch.path());
        if let [copy] = copies.as_slice() {
            assert!(is_new(&live), "round {round}");
            assert!(fs::read(copy.join("browser.db")).unwrap() == damaged);
            fs::remove_dir_all(copy).unwrap();
            for suffix in ["-wal", "-shm"] {
                let _ = fs::remove_file(scratch.join(&format!("browser.db{suffix}")));
            }
            fs::write(&live, &damaged).unwrap();
            finished += 1;
        } else {
            assert!(copies.is_empty(), "round {round}");
            assert!(fs::read(&live).unwrap() == damaged, "round {round}");
            let log = fs::metadata(scratch.join("browser.db-wal"));
            assert_eq!(log.map_or(0, |log| log.len()), 0, "round {round}");
            undone += u32::from(was_halfway);
            untouched += u32::from(!was_halfway);
        }
        assert!(!undo.exists(), "round {round}");
    }
    eprintln!("{untouched} stopped before the change, {undone} undone, {finished} finished");
    assert!(undone > 0, "no kill came while the library was replaced");
}

#[test]
fn without_room_for_the_copy_nothing_is_replaced() {
    on_a_disk("with_little_room", "size=32m,mode=0755");
}

#[test]
#[ignore = "run by without_room_for_the_copy_nothing_is_replaced"]
fn with_little_room() {
    for is_damaged in [true, false] {
        let scratch = Scratch::at(mounted().join("data"));
        fill(&scratch);
        let live = scratch.join("browser.db");
        if is_damaged {
            damage_header(&live);
        }
        let before = fs::read(&live).unwrap();
        let mut refused = 0;
        for free in (0..).step_by(300 * 1024) {
            let service = service(&scratch);
            leave_free(&mounted().join("filler"), free);
            let request = CmdRequest::unfenced(json!({ "src": "backups/new.db" }));
            let Err(error) = service.dispatch("admin.restore", &request) else {
                break;
            };
            assert_eq!(error.code, ErrorCode::DiskFull, "{free}: {error}");
            let message =
                "磁盘空间不足，放不下恢复前给原数据库的留底，没有恢复，原数据未改动。请清理出约 ";
            assert!(error.message.starts_with(message), "{error}");
            assert_eq!(service.writer().is_damaged(), is_damaged, "{free}");
            assert!(fs::read(&live).unwrap() == before, "{free}");
            assert!(damaged_copies(scratch.path()).is_empty(), "{free}");
            refused += 1;
        }
        assert!(refused > 10, "{refused}");
        assert!(is_new(&live));
        let copies = damaged_copies(scratch.path()).len();
        assert_eq!(copies, usize::from(is_damaged));
        assert_eq!(scratch.join("browser.db.pre-restore").exists(), !is_damaged);
    }
}

/// Fills the disk until only `bytes` are left.
fn leave_free(filler: &Path, bytes: u64) {
    let _ = fs::remove_file(filler);
    let mut file = fs::File::create(filler).unwrap();
    while file.write_all(&[1; 4096]).is_ok() {}
    let size = file.metadata().unwrap().len();
    file.set_len(size.saturating_sub(bytes)).unwrap();
}

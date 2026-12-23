//! DIFF-121 with the real program: killed at any moment, on a full disk and on one that
//! cannot be written.

mod support;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use mt_store::removed::{self, RemovedMovie};
use serde_json::{json, Value as Json};
use storaged::auth::RootKey;
use storaged::{ErrorCode, Service};
use support::{acquire, rows, run, seed, service, Scratch};

const MOVIES: i64 = 90;
const ROUNDS: usize = 48;

struct Process {
    child: Child,
    socket: PathBuf,
}

impl Process {
    fn start(scratch: &Scratch) -> Self {
        let socket = scratch.join("s.sock");
        let child = Command::new(env!("CARGO_BIN_EXE_mt-storaged"))
            .env("MT_INTERNAL_ROOT", "07".repeat(32))
            .env("MT_SOCKET", &socket)
            .env("MT_DATA_DIR", scratch.path())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        while UnixStream::connect(&socket).is_err() {
            std::thread::sleep(Duration::from_millis(2));
        }
        Self { child, socket }
    }

    /// Runs one command as the scan module. `None` when the process died first.
    fn call(socket: &Path, name: &str, body: &Json) -> Option<Json> {
        let token = RootKey::new([7; 32]).token("scan", 1);
        let body = body.to_string();
        let mut stream = UnixStream::connect(socket).ok()?;
        let head = format!(
            "POST /cmd/{name} HTTP/1.1\r\nHost: s\r\nConnection: close\r\n\
             X-MT-Module: scan@1\r\nX-MT-Internal-Token: {token}\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).ok()?;
        stream.write_all(body.as_bytes()).ok()?;
        let mut reply = String::new();
        stream.read_to_string(&mut reply).ok()?;
        let (head, body) = reply.split_once("\r\n\r\n")?;
        assert!(head.starts_with("HTTP/1.1 200"), "{reply}");
        serde_json::from_str::<Json>(body).ok()
    }
}

/// Everything about a movie except where it is.
const CONTENT: &str = "SELECT m.id, m.code, m.title, m.overview, m.created_at, m.updated_at, \
    (SELECT json_group_array(json_array(user_id, playback_position_ticks, updated_at)) \
       FROM user_data WHERE item_id=CAST(m.id AS TEXT)), \
    (SELECT json_group_array(json_array(id, tag, created_at)) FROM tags WHERE movie_id=m.id) \
    FROM movies m ORDER BY m.id";

fn fill(service: &Service) {
    seed(
        service,
        &format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {MOVIES})
             INSERT INTO movies (id, path, code, media_root, title, scraper_source, overview)
             SELECT i, '/a/0/' || i || '.mkv', i, '/a', 'T' || i, 'tmdb', hex(randomblob(2000)) FROM n;
             INSERT INTO user_data (user_id, item_id, playback_position_ticks)
             SELECT 'web', id, id FROM movies;
             INSERT INTO tags (movie_id, tag, created_at) SELECT id, 'favorite', '2026' FROM movies;"
        ),
    );
}

fn ids(service: &Service) -> BTreeSet<i64> {
    let ids = rows(service, "SELECT id FROM movies");
    ids.iter().map(|row| row[0].as_i64().unwrap()).collect()
}

/// Removes every movie of the library, 30 at a time.
fn removal(service: &Service) -> Vec<(&'static str, Json)> {
    let paths = rows(service, "SELECT id, path FROM movies ORDER BY id");
    let movies = paths
        .iter()
        .map(|row| json!({ "id": row[0], "path": row[1] }));
    let movies: Vec<_> = movies.collect();
    let requests = movies.chunks(30).map(|movies| {
        let args = json!({ "media_root": "/a", "movies": movies, "guard_report": {} });
        ("scan.remove_movies", args)
    });
    requests.collect()
}

/// Brings every saved movie back into `folder`, 30 at a time.
fn restoration(saved: &[RemovedMovie], folder: &str) -> Vec<(&'static str, Json)> {
    let requests = saved.chunks(30).map(|movies| {
        let movies = movies.iter().map(|movie| {
            let path = format!("{folder}/{}.mkv", movie.id);
            json!({ "entry": movie.entry, "path": path, "forget_scraped": false })
        });
        let movies: Vec<_> = movies.collect();
        (
            "scan.restore_movies",
            json!({ "media_root": "/a", "movies": movies }),
        )
    });
    requests.collect()
}

/// What a command changes on disk: the files of the archive, and the log of the database.
fn on_disk(scratch: &Scratch) -> (BTreeSet<(OsString, u64)>, Option<u64>) {
    let size = |path: PathBuf| std::fs::metadata(path).ok().map(|file| file.len());
    let folder = scratch.join(&removed::library_folder("/a"));
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let files = files.filter_map(|file| Some((file.file_name(), size(file.path())?)));
    (files.collect(), size(scratch.join("browser.db-wal")))
}

/// Kills the process a little after the `changes`-th change on disk, unless the requests end
/// before that.
fn kill_after(
    process: &mut Process,
    scratch: &Scratch,
    changes: usize,
    has_ended: impl Fn() -> bool,
) {
    let mut before = on_disk(scratch);
    for _ in 0..changes {
        loop {
            let now = on_disk(scratch);
            if std::mem::replace(&mut before, now) != before {
                break;
            }
            if has_ended() {
                return;
            }
        }
    }
    std::thread::sleep(Duration::from_micros(150) * (changes as u32 % 3));
    process.child.kill().unwrap();
}

/// After every kill each movie is in the database or in the archive, complete, once.
#[test]
fn no_movie_is_lost_or_doubled_whenever_the_process_is_killed() {
    let scratch = Scratch::new("killed");
    let original = {
        let service = service(&scratch);
        fill(&service);
        rows(&service, CONTENT)
    };
    let (mut killed, mut both, mut partial) = (0, 0, 0);
    for round in 1..=ROUNDS {
        let commands = {
            let saved = removed::list(scratch.path(), "/a");
            let is_restoring = round % 2 == 0 && !saved.is_empty();
            if is_restoring || saved.len() == MOVIES as usize {
                restoration(&saved, &format!("/a/{round}"))
            } else {
                removal(&service(&scratch))
            }
        };
        let mut process = Process::start(&scratch);
        let socket = process.socket.clone();
        let is_done = std::thread::scope(|scope| {
            let requests = scope.spawn(|| {
                let lease = json!({ "args": { "scope": "library:/a", "ttl_ms": 60_000 } });
                let lease = Process::call(&socket, "lease.acquire", &lease)?;
                for (name, args) in commands {
                    let fence = &lease["result"]["fence"];
                    let body = json!({ "scope": "library:/a", "fence": fence, "args": args });
                    Process::call(&socket, name, &body)?;
                }
                Some(())
            });
            let changes = round * 5 % 12 + 1;
            kill_after(&mut process, &scratch, changes, || requests.is_finished());
            requests.join().unwrap().is_some()
        });
        killed += u32::from(!is_done);
        let _ = process.child.kill();
        process.child.wait().unwrap();

        let saved = |()| -> BTreeSet<i64> {
            let saved = removed::list(scratch.path(), "/a").into_iter();
            saved.map(|movie| movie.id).collect()
        };
        let service = service(&scratch);
        let (present, before) = (ids(&service), saved(()));
        both += u32::from(!present.is_disjoint(&before));
        partial += u32::from(!present.is_empty() && !before.is_empty());
        // Any write makes storaged compare the two.
        run(&service, "catalog.categories.delete", json!({ "id": 1 }));
        let after = saved(());
        assert_eq!(
            present.len() + after.len(),
            MOVIES as usize,
            "round {round}"
        );
        assert!(present.is_disjoint(&after), "round {round}");

        // What is in the archive has everything it needs.
        let copy = Scratch::new("killed-copy");
        run(
            &service,
            "admin.snapshot",
            json!({ "dest": "backups/now.db", "overwrite": true }),
        );
        std::fs::copy(scratch.join("backups/now.db"), copy.join("browser.db")).unwrap();
        let folder = removed::library_folder("/a");
        std::fs::create_dir_all(copy.join(&folder)).unwrap();
        for batch in removed::batches(&scratch.join(&folder)).unwrap() {
            let name = batch.path.file_name().unwrap();
            std::fs::copy(&batch.path, copy.join(&folder).join(name)).unwrap();
        }
        let service = support::service(&copy);
        let lease = acquire(&service, "/a", "scan@1");
        for (name, args) in restoration(&removed::list(copy.path(), "/a"), "/a/copy") {
            lease.run(&service, name, args);
        }
        assert_eq!(rows(&service, CONTENT), original, "round {round}");
    }
    eprintln!(
        "{ROUNDS} rounds, {killed} killed before the end, {both} with movies in both places, \
         {partial} with some in each"
    );
    assert!(
        both > 0,
        "no kill came between the archive and the database"
    );
}

/// Runs `inner` of this program again with a file system of its own at `$MOUNT`. Needs user
/// namespaces; without them the test is skipped.
fn on_a_disk(inner: &str, options: &str) {
    let directory = Scratch::new("disk");
    let script = r#"mount -t tmpfs -o "$1" tmpfs "$2" || exit 77
        MOUNT="$2" exec "$3" --exact "$4" --ignored --nocapture"#;
    let output = Command::new("unshare")
        .args([
            "--user",
            "--map-current-user",
            "--keep-caps",
            "--mount",
            "sh",
            "-c",
            script,
            "sh",
        ])
        .arg(options)
        .arg(directory.path())
        .arg(std::env::current_exe().unwrap())
        .arg(inner)
        .output();
    let Ok(output) = output else {
        return eprintln!("skipped: unshare is not installed");
    };
    let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    if output.status.code() == Some(77) || text.contains("unshare failed") {
        return eprintln!("skipped: user namespaces are not available");
    }
    assert!(output.status.success(), "{text}");
    assert!(text.contains("1 passed"), "{text}");
}

fn mounted() -> PathBuf {
    PathBuf::from(std::env::var_os("MOUNT").expect("run by on_a_disk"))
}

/// Removing every movie of `service` fails for `reason` and changes nothing.
fn refuses_to_remove(service: &Service, reason: &str) {
    let before = rows(service, CONTENT);
    let lease = acquire(service, "/a", "scan@1");
    for (name, args) in removal(service) {
        let error = service.dispatch(name, &lease.request(args)).unwrap_err();
        assert_eq!(error.code, ErrorCode::ArchiveFailed, "{error}");
        assert_eq!(
            error.message,
            format!("没有清理文件已不存在的影片，因为它们的记录存不进数据目录的 removed 文件夹：{reason}")
        );
    }
    assert_eq!(rows(service, CONTENT), before);
}

#[test]
fn nothing_is_removed_on_a_full_disk() {
    on_a_disk("on_a_full_disk", "size=8m,mode=0755");
}

#[test]
#[ignore = "run by nothing_is_removed_on_a_full_disk"]
fn on_a_full_disk() {
    let scratch = Scratch::at(mounted().join("data"));
    let service = service(&scratch);
    fill(&service);
    let mut filler = std::fs::File::create(mounted().join("filler")).unwrap();
    while filler.write_all(&[1; 4096]).is_ok() {}
    refuses_to_remove(&service, "磁盘空间不足");
    let folder = scratch.join(&removed::library_folder("/a"));
    let left = std::fs::read_dir(folder).map_or(0, Iterator::count);
    assert_eq!(left, 0, "half a file takes the space it needs");

    // Space comes back, and so does the cleanup.
    drop(filler);
    std::fs::remove_file(mounted().join("filler")).unwrap();
    let lease = acquire(&service, "/a", "scan@1");
    for (name, args) in removal(&service) {
        assert_eq!(lease.run(&service, name, args), json!({ "removed": 30 }));
    }
}

#[test]
fn nothing_is_removed_when_the_archive_is_read_only() {
    on_a_disk("on_a_read_only_disk", "size=16m,mode=0755");
}

#[test]
#[ignore = "run by nothing_is_removed_when_the_archive_is_read_only"]
fn on_a_read_only_disk() {
    let scratch = Scratch::at(mounted().join("data"));
    let service = service(&scratch);
    fill(&service);
    // Only the archive, because a database on such a disk cannot change anyway.
    let archive = scratch.join("removed");
    std::fs::create_dir(&archive).unwrap();
    for options in ["bind", "remount,bind,ro"] {
        let mut mount = Command::new("mount");
        mount.args(["-o", options]).args([&archive, &archive]);
        assert!(mount.status().unwrap().success(), "{options}");
    }
    refuses_to_remove(&service, "数据目录是只读的");
}

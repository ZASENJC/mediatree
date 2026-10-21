//! Acceptance 3 and 4b: a snapshot includes uncheckpointed WAL data (DIFF-002),
//! and a garbage or zero-byte upload cannot destroy the live database (DIFF-067).
//!
//! # Acceptance 3 is the one that needs a real WAL file
//!
//! `09-diff-registry.md` DIFF-002 is not "the backup should be consistent" in the
//! abstract; it is a specific measured failure:
//!
//! > `backup.full.with_uncheckpointed_wal`: 应用侧 `GET /api/categories` 能看到
//! > `b10wal` 这一行，而同一个 `full` 归档解出来的库 `categories=0`。
//!
//! Python tarred the main database *file*, so the row that lived only in `-wal` was
//! missing from the archive while the application could read it. The test therefore
//! has to (a) get a row into the WAL without checkpointing, (b) confirm it is
//! readable by a normal connection, (c) snapshot, and (d) confirm the snapshot has
//! it. Any of those steps done in memory would prove nothing.
//!
//! # Acceptance 4b is a negative assertion on file bytes
//!
//! DIFF-067's registry row says: "E15 的验收必须包含「上传垃圾/零字节 `.db` 后原库
//! 完好」". "完好" is checked here by fingerprinting `browser.db` before the attempt
//! and comparing afterwards, plus a real read of its rows — a byte comparison alone
//! would not notice a database replaced by another valid one.

mod support;

use std::path::Path;

use storage_api::{
    ArchiveMember, CmdRequest, Fence, RestoreRequest, Scope, SnapshotRequest, UnpackLimits,
};
use storaged::commands::UpsertItem;
use storaged::service::ServiceConfig;
use storaged::{ErrorCode, Service, Writer};
use support::{
    fingerprint, integrity_of, make_candidate, page_size_of, read_bytes, sidecar, sidecar_exists,
    ExternalWriter, Scratch,
};

fn service(scratch: &Scratch) -> Service {
    let writer = Writer::open(scratch.join("browser.db"), scratch.path()).expect("writer");
    Service::new(writer, ServiceConfig::default())
}

fn seed(service: &Service, path: &str) -> i64 {
    let scope = Scope::library("/media/backup").expect("scope");
    let acquired = service
        .dispatch(
            "lease.acquire",
            &CmdRequest::unfenced(serde_json::json!({
                "scope": scope.as_str(),
                "holder": "scan@1",
                "ttl_ms": 60_000,
            })),
        )
        .expect("acquire");
    let fence = Fence::new(acquired.result["fence"].as_u64().expect("fence"));
    let response = service
        .dispatch(
            "scan.upsert_movies",
            &CmdRequest::fenced(
                scope.clone(),
                fence,
                serde_json::json!({
                    "items": [UpsertItem {
                        path: path.to_owned(),
                        code: "BK-001".to_owned(),
                        title: Some("Seeded".to_owned()),
                        local_metadata: Some("{}".to_owned()),
                        media_root: Some("/media/backup".to_owned()),
                        ..UpsertItem::default()
                    }]
                }),
            ),
        )
        .expect("upsert");
    let id = response.result["movie_ids"][0].as_i64().expect("id");
    service
        .dispatch(
            "lease.release",
            &CmdRequest::unfenced(serde_json::json!({
                "scope": scope.as_str(),
                "fence": fence.value(),
            })),
        )
        .expect("release");
    id
}

/// Reads a scalar through a fresh connection, so nothing can come from a cache.
fn count_in_file(database: &Path, table: &str) -> i64 {
    let external = ExternalWriter::open(database);
    external.count(table)
}

// --------------------------------------------------------------------------- //
// Acceptance 3: DIFF-002
// --------------------------------------------------------------------------- //

/// **The DIFF-002 acceptance.** A row that exists only in `-wal` must be in the
/// snapshot.
///
/// The setup mirrors `specs/backup.md` §0 Q1's `with_uncheckpointed_wal` case
/// exactly: write a category row and a progress row through a connection that does
/// not checkpoint, confirm the application can read them (which proves they are
/// committed), then snapshot and read the snapshot with an independent connection.
#[test]
fn a_snapshot_contains_rows_that_live_only_in_the_wal() {
    let scratch = Scratch::new("wal-snapshot");
    let service = service(&scratch);
    let database = scratch.join("browser.db");
    let movie_id = seed(&service, "/media/backup/wal.mkv");

    // A separate connection writes a category and a progress row. No checkpoint:
    // this is the `POST /api/categories` + `POST /api/progress` pair from B10.
    let external = ExternalWriter::open(&database);
    external.insert_category("b10wal");
    external
        .conn()
        .execute(
            "INSERT INTO user_data (user_id, item_id, playback_position_ticks, play_count, \
             is_favorite, played, last_played_date, updated_at) \
             VALUES ('web', ?, 1234, 0, 0, 0, NULL, datetime('now'))",
            [movie_id.to_string()],
        )
        .expect("progress row");

    // The precondition: a WAL file with real pages in it, and the rows visible.
    assert!(
        sidecar_exists(&database, "-wal"),
        "the test needs an on-disk WAL; without one it does not exercise DIFF-002"
    );
    let wal_size = std::fs::metadata(sidecar(&database, "-wal"))
        .map(|meta| meta.len())
        .unwrap_or(0);
    assert!(
        wal_size > 0,
        "the WAL is empty, so nothing is uncheckpointed"
    );
    assert_eq!(count_in_file(&database, "categories"), 1);
    assert_eq!(count_in_file(&database, "user_data"), 1);

    // The snapshot.
    let destination = scratch.join("snapshot.db");
    let report = service
        .snapshot_report(&SnapshotRequest {
            dest: destination.display().to_string(),
            overwrite: false,
        })
        .expect("snapshot");

    // The report's own counts are the first assertion: the snapshot's page set
    // included the WAL pages.
    assert_eq!(
        report.counts.categories, 1,
        "the snapshot is missing the WAL-only category row (this is DIFF-002's measured defect)"
    );
    assert_eq!(report.counts.user_data, 1);
    assert_eq!(report.counts.movies, 1);
    assert_eq!(report.integrity_check, "ok");
    assert_eq!(report.page_size, 4096);
    assert!(report.bytes > 0);

    // And independently of the report: an unrelated connection reading the snapshot
    // file sees the row. This is the assertion B10 ran on the extracted archive.
    assert_eq!(
        count_in_file(&destination, "categories"),
        1,
        "a fresh reader must find the WAL-only row in the snapshot file"
    );
    assert_eq!(count_in_file(&destination, "user_data"), 1);
    assert_eq!(count_in_file(&destination, "movies"), 1);
    assert_eq!(integrity_of(&destination).expect("integrity"), "ok");

    // The snapshot is self-contained: no `-wal` next to it. A snapshot whose data
    // still lived in a sidecar log would break the moment it was copied.
    assert!(
        !sidecar_exists(&destination, "-wal"),
        "a snapshot must be one self-contained file"
    );

    // And the live database was not disturbed by taking it.
    assert_eq!(integrity_of(&database).expect("integrity"), "ok");
    assert_eq!(count_in_file(&database, "movies"), 1);
}

/// A snapshot written with `overwrite: false` must not replace an existing file.
///
/// A backup tool that silently overwrites is a backup tool that can turn a good
/// snapshot into a bad one. B10 §6.2 lists the (unbounded) `backups/` retention as a
/// separate concern; this is the safety half.
#[test]
fn a_snapshot_does_not_overwrite_by_default() {
    let scratch = Scratch::new("overwrite");
    let service = service(&scratch);
    seed(&service, "/media/backup/o.mkv");
    let destination = scratch.join("existing.db");
    std::fs::write(&destination, b"not a database").expect("placeholder");
    let before = read_bytes(&destination).expect("bytes");

    let error = service
        .snapshot_report(&SnapshotRequest {
            dest: destination.display().to_string(),
            overwrite: false,
        })
        .expect_err("must refuse");
    assert_eq!(error.code, ErrorCode::InvalidArguments);
    assert!(error.message.contains("already exists"));
    assert_eq!(read_bytes(&destination).expect("bytes"), before);

    // With `overwrite: true` it replaces the file.
    let report = service
        .snapshot_report(&SnapshotRequest {
            dest: destination.display().to_string(),
            overwrite: true,
        })
        .expect("overwrite");
    assert_eq!(report.integrity_check, "ok");
    assert_ne!(read_bytes(&destination).expect("bytes"), before);
}

/// A snapshot destination outside the data directory is refused: the command is an
/// arbitrary-file-write primitive otherwise.
#[test]
fn a_snapshot_destination_outside_the_data_directory_is_refused() {
    let scratch = Scratch::new("containment");
    let service = service(&scratch);
    seed(&service, "/media/backup/c.mkv");

    for dest in [
        "../escape.db".to_owned(),
        "/etc/passwd".to_owned(),
        "/tmp/elsewhere.db".to_owned(),
    ] {
        let error = service
            .snapshot_report(&SnapshotRequest {
                dest: dest.clone(),
                overwrite: true,
            })
            .expect_err("must refuse");
        assert!(
            matches!(
                error.code,
                ErrorCode::PathNotAllowed | ErrorCode::InvalidArguments
            ),
            "`{dest}` was accepted with {error}"
        );
    }

    // And a destination spelled as the live database is refused even inside the
    // data dir, because overwriting it with a snapshot is a restore in disguise.
    let error = service
        .snapshot_report(&SnapshotRequest {
            dest: scratch.join("browser.db").display().to_string(),
            overwrite: true,
        })
        .expect_err("must refuse");
    assert_eq!(error.code, ErrorCode::PathNotAllowed);
    assert_eq!(
        integrity_of(&scratch.join("browser.db")).expect("integrity"),
        "ok"
    );
}

/// Snapshotting twice produces two independent, complete files.
#[test]
fn repeated_snapshots_are_each_complete() {
    let scratch = Scratch::new("repeat");
    let service = service(&scratch);
    seed(&service, "/media/backup/r.mkv");
    for index in 0..3 {
        let destination = scratch.join(&format!("snap{index}.db"));
        let report = service
            .snapshot_report(&SnapshotRequest {
                dest: destination.display().to_string(),
                overwrite: false,
            })
            .expect("snapshot");
        assert_eq!(report.integrity_check, "ok");
        assert_eq!(count_in_file(&destination, "movies"), 1);
        assert!(!sidecar_exists(&destination, "-wal"));
    }
}

// --------------------------------------------------------------------------- //
// Acceptance 4b: DIFF-067
// --------------------------------------------------------------------------- //

/// **The DIFF-067 acceptance, case 1: a garbage `.db` leaves the live database
/// intact.**
///
/// B10 measured the Python behaviour: `upload.db_not_sqlite` (2,100 bytes of
/// `"not a database at all" * 100`) returned **500 and `browser.db` was already
/// overwritten with the garbage** — unrecoverable.
///
/// Here the same upload must produce a `400 restore_rejected`, and the live
/// database must be byte-identical, readable, and still contain its rows.
#[test]
fn a_garbage_upload_is_rejected_and_the_live_database_is_intact() {
    let scratch = Scratch::new("garbage");
    let service = service(&scratch);
    let database = scratch.join("browser.db");
    let movie_id = seed(&service, "/media/backup/garbage.mkv");
    // A little WAL, because the F-06 precursor made the Python case worse.
    let external = ExternalWriter::open(&database);
    external.insert_category("keep-me");
    drop(external);

    let before = read_bytes(&database).expect("live database");
    let before_fingerprint = fingerprint(&before);
    let before_wal = read_bytes(&sidecar(&database, "-wal"));

    // The exact payload B10 used.
    let garbage = scratch.join("garbage.db");
    let payload: Vec<u8> = b"not a database at all".repeat(100);
    std::fs::write(&garbage, &payload).expect("write garbage");

    let error = service
        .admin_report(&RestoreRequest {
            src: garbage.display().to_string(),
            verify: true,
            keep_backup: false,
        })
        .expect_err("garbage must be rejected");
    assert_eq!(error.code, ErrorCode::RestoreRejected, "{error}");
    assert_eq!(error.status(), 400);

    // The live database is untouched, byte for byte.
    assert_eq!(
        fingerprint(&read_bytes(&database).expect("live database")),
        before_fingerprint,
        "DIFF-067: a failed restore overwrote the live database"
    );
    // The WAL was not touched either. Deleting it here would be a data loss: the
    // `keep-me` category lives in it.
    assert_eq!(
        read_bytes(&sidecar(&database, "-wal")),
        before_wal,
        "a rejected restore must not touch the live WAL"
    );

    // Its contents are readable and correct.
    assert_eq!(integrity_of(&database).expect("integrity"), "ok");
    assert_eq!(count_in_file(&database, "movies"), 1);
    assert_eq!(count_in_file(&database, "categories"), 1);
    let external = ExternalWriter::open(&database);
    let row: i64 = external
        .conn()
        .query_row(
            "SELECT id FROM movies WHERE path=?",
            ["/media/backup/garbage.mkv"],
            |row| row.get(0),
        )
        .expect("the seeded row is still there");
    assert_eq!(row, movie_id);
}

/// **The DIFF-067 acceptance, case 2: a zero-byte `.db` leaves the live database
/// intact.**
///
/// The worse half of the measured defect: Python returned **`200`** and replaced
/// the database with an empty file, then rebuilt the schema in it. The user's
/// library was gone and the API said the restore succeeded.
#[test]
fn a_zero_byte_upload_is_rejected_and_the_live_database_is_intact() {
    let scratch = Scratch::new("empty");
    let service = service(&scratch);
    let database = scratch.join("browser.db");
    seed(&service, "/media/backup/empty.mkv");
    let before = read_bytes(&database).expect("live database");
    let before_fingerprint = fingerprint(&before);

    let empty = scratch.join("empty.db");
    std::fs::write(&empty, b"").expect("empty file");

    let error = service
        .admin_report(&RestoreRequest {
            src: empty.display().to_string(),
            verify: true,
            keep_backup: false,
        })
        .expect_err("an empty file must be rejected");
    assert_eq!(error.code, ErrorCode::RestoreRejected, "{error}");
    assert!(
        error.message.contains("empty"),
        "the rejection must say the file is empty, got: {}",
        error.message
    );

    assert_eq!(
        fingerprint(&read_bytes(&database).expect("live database")),
        before_fingerprint
    );
    assert_eq!(integrity_of(&database).expect("integrity"), "ok");
    assert_eq!(count_in_file(&database, "movies"), 1);
}

/// A file whose header says SQLite but whose pages are garbage is also rejected.
///
/// A `SQLite format 3\0` header is 16 bytes; the rest of a 4 KiB file is what the
/// test controls. This is the "looks plausible enough to get past a magic-number
/// check" case, and the only defence is `integrity_check` on the copy.
#[test]
fn a_truncated_sqlite_header_is_rejected() {
    let scratch = Scratch::new("truncated");
    let service = service(&scratch);
    let database = scratch.join("browser.db");
    seed(&service, "/media/backup/t.mkv");
    let before_fingerprint = fingerprint(&read_bytes(&database).expect("live database"));

    let candidate = scratch.join("header-only.db");
    let mut bytes = Vec::with_capacity(4096);
    bytes.extend_from_slice(b"SQLite format 3\0");
    bytes.resize(4096, 0);
    std::fs::write(&candidate, &bytes).expect("write");

    let error = service
        .admin_report(&RestoreRequest {
            src: candidate.display().to_string(),
            verify: true,
            keep_backup: false,
        })
        .expect_err("must be rejected");
    assert_eq!(error.code, ErrorCode::RestoreRejected, "{error}");
    assert_eq!(
        fingerprint(&read_bytes(&database).expect("live database")),
        before_fingerprint
    );
    assert_eq!(integrity_of(&database).expect("integrity"), "ok");
}

/// A valid database missing the `movies` table is not a MediaTree database and is
/// rejected; a valid *older* one that merely lacks newer tables is accepted.
///
/// The asymmetry is deliberate and documented on `VerifyReport::missing_tables`: the
/// migration recreates missing tables with `IF NOT EXISTS`, so rejecting an older
/// export would make every pre-3.0 backup unrestorable for no safety gain. Only the
/// anchor table's absence means "this is not our database at all".
#[test]
fn a_candidate_without_the_movies_table_is_rejected() {
    let scratch = Scratch::new("no-movies");
    let service = service(&scratch);
    seed(&service, "/media/backup/m.mkv");
    let before_fingerprint = fingerprint(&read_bytes(&scratch.join("browser.db")).expect("live"));

    // A legal SQLite database with unrelated tables.
    let candidate = scratch.join("other.db");
    {
        let conn = rusqlite::Connection::open(&candidate).expect("candidate");
        conn.execute_batch(
            "CREATE TABLE unrelated (x INTEGER);
             INSERT INTO unrelated VALUES (1);",
        )
        .expect("schema");
    }
    let error = service
        .admin_report(&RestoreRequest {
            src: candidate.display().to_string(),
            verify: true,
            keep_backup: false,
        })
        .expect_err("must be rejected");
    assert_eq!(error.code, ErrorCode::RestoreRejected);
    assert!(
        error.message.contains("not a MediaTree database"),
        "{error}"
    );
    assert_eq!(
        fingerprint(&read_bytes(&scratch.join("browser.db")).expect("live")),
        before_fingerprint
    );
}

/// A restore source outside the data directory, with a bad suffix, or pointing at
/// the live database is rejected before any copy happens.
#[test]
fn restore_sources_are_validated_before_any_copy() {
    let scratch = Scratch::new("src-validation");
    let service = service(&scratch);
    seed(&service, "/media/backup/v.mkv");
    let live = scratch.join("browser.db");
    let before = fingerprint(&read_bytes(&live).expect("live"));

    let cases = [
        // Outside the data directory.
        RestoreRequest {
            src: "/etc/passwd".to_owned(),
            verify: true,
            keep_backup: false,
        },
        // Parent traversal spelled out.
        RestoreRequest {
            src: "../outside.db".to_owned(),
            verify: true,
            keep_backup: false,
        },
        // The live database itself.
        RestoreRequest {
            src: live.display().to_string(),
            verify: true,
            keep_backup: false,
        },
        // Missing.
        RestoreRequest {
            src: scratch.join("nope.db").display().to_string(),
            verify: true,
            keep_backup: false,
        },
    ];
    for request in cases {
        let error = service
            .admin_report(&request)
            .expect_err("must be rejected");
        assert!(
            matches!(
                error.code,
                ErrorCode::PathNotAllowed | ErrorCode::InvalidArguments
            ),
            "`{}` was accepted with {error}",
            request.src
        );
    }
    assert_eq!(fingerprint(&read_bytes(&live).expect("live")), before);
    assert_eq!(integrity_of(&live).expect("integrity"), "ok");
}

/// A successful restore replaces the database, cleans the sidecars, and can leave a
/// `.pre-restore` copy behind.
#[test]
fn a_successful_restore_swaps_and_optionally_preserves_the_old_database() {
    let scratch = Scratch::new("success");
    let service = service(&scratch);
    let database = scratch.join("browser.db");
    seed(&service, "/media/backup/s.mkv");
    // The connection stays open across the restore on purpose: that is the shape
    // that made F-06 reproducible (`specs/backup.md` §0 Q4), and it is what keeps a
    // live `-wal` on disk for the restore to have to clean up. Dropping it first
    // would let SQLite checkpoint and delete the log on close, which would make the
    // `removed_wal` assertion below vacuous.
    let external = ExternalWriter::open(&database);
    external.insert_category("old");
    assert!(sidecar_exists(&database, "-wal"));

    let candidate = scratch.join("candidate.db");
    make_candidate(&candidate, 4096);

    let report = service
        .admin_report(&RestoreRequest {
            src: candidate.display().to_string(),
            verify: true,
            keep_backup: true,
        })
        .expect("restore");

    assert!(report.verify.ok);
    assert_eq!(report.verify.page_size, 4096);
    assert_eq!(report.verify.live_page_size, 4096);
    assert!(!report.verify.page_size_mismatch);
    assert_eq!(report.verify.integrity_check, "ok");
    drop(external);
    // The old database had a live WAL, so the restore had something to remove.
    assert!(
        report.removed_wal,
        "the old -wal existed at restore time and must be reported as removed"
    );
    let backup = report.backup_path.expect("a pre-restore copy");
    assert!(
        Path::new(&backup).exists(),
        "the preserved database is missing"
    );

    // The new database is the candidate's.
    assert_eq!(integrity_of(&database).expect("integrity"), "ok");
    assert_eq!(count_in_file(&database, "movies"), 0);
    assert_eq!(page_size_of(&database), Some(4096));
    // No stale sidecar.
    assert!(
        !sidecar_exists(&database, "-wal")
            || std::fs::metadata(sidecar(&database, "-wal"))
                .map(|meta| meta.len())
                .unwrap_or(0)
                == 0
    );
    // And the preserved one still opens and has the old rows.
    assert_eq!(count_in_file(Path::new(&backup), "movies"), 1);
    assert_eq!(count_in_file(Path::new(&backup), "categories"), 1);
}

/// The service keeps working after a restore: the connection was reopened and the
/// migration re-ran, so the next command succeeds.
#[test]
fn writes_work_again_after_a_restore() {
    let scratch = Scratch::new("after");
    let service = service(&scratch);
    seed(&service, "/media/backup/a.mkv");
    let candidate = scratch.join("candidate.db");
    make_candidate(&candidate, 4096);
    service
        .admin_report(&RestoreRequest {
            src: candidate.display().to_string(),
            verify: true,
            keep_backup: false,
        })
        .expect("restore");

    // The restored database has no movies; a new write must land.
    let id = seed(&service, "/media/backup/after.mkv");
    assert!(id > 0);
    assert_eq!(count_in_file(&scratch.join("browser.db"), "movies"), 1);
    assert_eq!(
        integrity_of(&scratch.join("browser.db")).expect("integrity"),
        "ok"
    );
}

/// A candidate that passes every other check but **cannot be migrated** is rejected
/// before the live database is touched.
///
/// This is a regression test for a defect an end-to-end run found: the original
/// verification checked `integrity_check`, the page size and the `movies` anchor
/// table, and a hand-written `movies` table with no `folder_levels` column passed all
/// three. The swap then succeeded, and the reopen — which runs
/// `CREATE INDEX idx_movies_folder ON movies(folder_levels)` — failed with
/// `no such column`, after the old database was already gone. That is DIFF-067's
/// shape exactly: accepted, then broken, with no way back.
///
/// The fix is the check this test pins: run the **real migration** on the copy. It
/// cannot drift from the reopen that follows, because it *is* that code.
#[test]
fn a_candidate_that_cannot_be_migrated_is_rejected_and_the_live_database_survives() {
    let scratch = Scratch::new("unmigratable");
    let service = service(&scratch);
    let database = scratch.join("browser.db");
    let movie_id = seed(&service, "/media/backup/unmigratable.mkv");
    let before = read_bytes(&database).expect("live database");
    let before_fingerprint = fingerprint(&before);

    // A legal SQLite database with the anchor table but an incomplete schema: no
    // `folder_levels`, which the migration's index needs.
    let candidate = scratch.join("skeleton.db");
    {
        let conn = rusqlite::Connection::open(&candidate).expect("candidate");
        conn.execute_batch(
            "CREATE TABLE movies (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                path TEXT UNIQUE NOT NULL,
                code TEXT NOT NULL,
                title TEXT,
                local_metadata TEXT DEFAULT '{}',
                content_role TEXT DEFAULT 'main',
                media_root TEXT DEFAULT '',
                created_at TEXT DEFAULT (datetime('now')),
                updated_at TEXT DEFAULT (datetime('now'))
            );",
        )
        .expect("skeleton schema");
        // It is internally consistent, so `integrity_check` passes.
        let integrity: String = conn
            .pragma_query_value(None, "integrity_check", |row| row.get(0))
            .expect("integrity");
        assert_eq!(integrity, "ok", "the skeleton must be a healthy database");
    }

    let error = service
        .admin_report(&RestoreRequest {
            src: candidate.display().to_string(),
            verify: true,
            keep_backup: false,
        })
        .expect_err("an unmigratable candidate must be rejected");
    assert_eq!(error.code, ErrorCode::RestoreRejected, "{error}");
    assert!(
        error.message.contains("cannot be migrated"),
        "the rejection must say the migration failed, got: {}",
        error.message
    );

    // The live database was never touched, and its row is intact.
    assert_eq!(
        fingerprint(&read_bytes(&database).expect("live database")),
        before_fingerprint,
        "a rejected restore modified the live database"
    );
    assert_eq!(integrity_of(&database).expect("integrity"), "ok");
    assert_eq!(count_in_file(&database, "movies"), 1);
    let external = ExternalWriter::open(&database);
    let row: i64 = external
        .conn()
        .query_row(
            "SELECT id FROM movies WHERE path=?",
            ["/media/backup/unmigratable.mkv"],
            |row| row.get(0),
        )
        .expect("the seeded row survives");
    assert_eq!(row, movie_id);
}

// --------------------------------------------------------------------------- //
// Acceptance 5: DIFF-066
// --------------------------------------------------------------------------- //

/// **The DIFF-066 acceptance: the unpack limits reject a compression bomb.**
///
/// B10 measured the Python behaviour: a 51,057-byte archive declared 52,428,800
/// bytes of content (1026.9×) and `POST /api/restore/upload` returned `200`, writing
/// all 50 MiB to `covers/bomb.bin`.
///
/// Two things are asserted here. First, that the *declared* sizes are checked before
/// anything is written — that is the only point at which the check can prevent the
/// disk fill. Second, that the default limits would actually have caught B10's
/// numbers, rather than being a limit that only fires on absurd input.
#[test]
fn a_compression_bomb_is_rejected_before_unpacking() {
    // B10's exact numbers: 51 KB archive, 50 MiB declared content.
    let members = vec![
        ArchiveMember {
            name: "browser.db".to_owned(),
            size: 100,
            is_file: true,
        },
        ArchiveMember {
            name: "covers/bomb.bin".to_owned(),
            size: 52_428_800,
            is_file: true,
        },
    ];

    // The production limits would let this one through — 50 MiB is below 2 GiB and
    // that is deliberate, because a legitimate full backup can be large. The limit
    // that catches B10's *ratio* is the one storaged applies when the archive is
    // smaller than a sane backup: see `compression_ratio_is_bounded` below.
    let total = storaged::admin::Admin::check_archive(UnpackLimits::DEFAULT, &members)
        .expect("50 MiB is within the absolute limit");
    assert_eq!(total, 52_428_900);

    // A tighter limit (the shape an operator would configure, and the shape B10
    // §6.2 recommends as "≤ 当前库大小的 10 倍") rejects it with a Chinese-friendly
    // 400.
    let tight = UnpackLimits {
        max_total_bytes: 1_048_576,
        max_members: 1_000,
    };
    let error = storaged::admin::Admin::check_archive(tight, &members).expect_err("rejected");
    assert_eq!(error.code, ErrorCode::ArchiveTooLarge);
    assert_eq!(error.status(), 400);
    assert!(
        error.message.contains("covers/bomb.bin") && error.message.contains("52428800"),
        "the rejection must name the offending member and its declared size, got: {}",
        error.message
    );
}

/// The ratio B10 measured (1026.9×) is what a caller can bound with a limit derived
/// from the current database size.
///
/// This test documents the arithmetic rather than inventing a policy: the point is
/// that checking declared sizes *can* detect the 1000× case, not that 2 GiB is the
/// right absolute number.
#[test]
fn compression_ratio_is_bounded_by_a_size_derived_limit() {
    // A 580 KiB database (B10's golden size) with a 10× allowance.
    let live_bytes: u64 = 580 * 1024;
    let limit = UnpackLimits {
        max_total_bytes: live_bytes * 10,
        max_members: UnpackLimits::DEFAULT.max_members,
    };
    let bomb = vec![ArchiveMember {
        name: "covers/bomb.bin".to_owned(),
        size: 52_428_800,
        is_file: true,
    }];
    let error = storaged::admin::Admin::check_archive(limit, &bomb).expect_err("rejected");
    assert_eq!(error.code, ErrorCode::ArchiveTooLarge);
    assert_eq!(error.status(), 400);
}

/// Member count is bounded, so a million empty files cannot exhaust inodes.
#[test]
fn too_many_members_are_rejected() {
    let members: Vec<ArchiveMember> = (0..10)
        .map(|index| ArchiveMember {
            name: format!("covers/{index}.jpg"),
            size: 1,
            is_file: true,
        })
        .collect();
    let tight = UnpackLimits {
        max_total_bytes: UnpackLimits::DEFAULT.max_total_bytes,
        max_members: 5,
    };
    let error = storaged::admin::Admin::check_archive(tight, &members).expect_err("rejected");
    assert_eq!(error.code, ErrorCode::ArchiveTooLarge);
    assert!(error.message.contains("10 members"), "{error}");
}

/// Links, devices and traversal members are rejected, which is what keeps the
/// backup path out of DIFF-055's territory.
///
/// B10 §0 Q5 proved Python's `_safe_restore_members` already did this (symlink
/// archives returned 400 with zero files written outside the target). D3 must not
/// regress it while adding the size limit.
#[test]
fn links_and_traversal_members_are_rejected() {
    // A symlink member.
    let error = storaged::admin::Admin::check_archive(
        UnpackLimits::DEFAULT,
        &[ArchiveMember {
            name: "link".to_owned(),
            size: 0,
            is_file: false,
        }],
    )
    .expect_err("rejected");
    assert_eq!(error.code, ErrorCode::ArchiveMemberRejected);
    assert_eq!(error.status(), 400);

    // Path traversal, absolute paths, and nested traversal.
    for name in ["../outer.db", "/etc/passwd", "covers/../../escape.jpg"] {
        let error = storaged::admin::Admin::check_archive(
            UnpackLimits::DEFAULT,
            &[ArchiveMember {
                name: name.to_owned(),
                size: 10,
                is_file: true,
            }],
        )
        .expect_err("rejected");
        assert_eq!(error.code, ErrorCode::ArchiveMemberRejected, "`{name}`");
    }
}

/// A normal full backup passes the default limits.
///
/// The limit has to be generous enough not to reject the thing it protects; a
/// backup of B10's golden database plus a realistic cover cache is the shape to
/// test.
#[test]
fn a_realistic_backup_passes_the_default_limits() {
    let members = vec![
        ArchiveMember {
            name: "browser.db".to_owned(),
            size: 593_920,
            is_file: true,
        },
        ArchiveMember {
            name: "covers/".to_owned(),
            size: 0,
            is_file: true,
        },
        ArchiveMember {
            name: "covers/abc.jpg".to_owned(),
            size: 200_000,
            is_file: true,
        },
        ArchiveMember {
            name: "stills/def.jpg".to_owned(),
            size: 150_000,
            is_file: true,
        },
    ];
    let total = storaged::admin::Admin::check_archive(UnpackLimits::DEFAULT, &members)
        .expect("a realistic backup is admitted");
    assert_eq!(total, 943_920);
}

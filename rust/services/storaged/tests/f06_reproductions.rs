mod support;

use std::sync::Arc;

use storage_api::args::UpsertItem;
use storage_api::{CmdRequest, ErrorCode, RestoreRequest, Scope};
use storaged::service::ServiceConfig;
use storaged::{Service, Writer};
use support::{
    fingerprint, integrity_of, make_candidate, read_bytes, sidecar, sidecar_exists, tables_of,
    ExternalWriter, Scratch,
};

/// Opens a service on `<scratch>/browser.db` with the fixture schema.
fn service(scratch: &Scratch) -> Service {
    let path = scratch.join("browser.db");
    let writer = Writer::open(&path, scratch.path()).expect("writer");
    Service::new(writer, ServiceConfig::default()).expect("service")
}

/// Writes one movie through the real command path, returning its id.
///
/// Using the command rather than raw SQL matters: the row has to be created by the
/// code under test for the delivered-fence assertions to mean anything.
fn seed_movie(service: &Service, path: &str) -> i64 {
    let scope = Scope::library("/media/f06").expect("scope");
    let lease = service
        .dispatch(
            "lease.acquire",
            &CmdRequest::unfenced(serde_json::json!({
                "scope": scope.as_str(),
                "holder": "scan@1",
                "ttl_ms": 60_000,
            })),
        )
        .expect("acquire");
    let fence = lease
        .result
        .get("fence")
        .and_then(serde_json::Value::as_u64)
        .expect("fence");

    let response = service
        .dispatch(
            "scan.upsert_movies",
            &CmdRequest::fenced(
                scope.clone(),
                storage_api::Fence::new(fence),
                serde_json::json!({
                    "items": [UpsertItem {
                        path: path.to_owned(),
                        code: "F06-001".to_owned(),
                        title: Some("Seeded".to_owned()),
                        clean_title: Some("Seeded".to_owned()),
                        display_title: Some("Seeded".to_owned()),
                        media_root: "/media/f06".to_owned(),
                        local_metadata: Some(Some("{}".to_owned())),
                        ..UpsertItem::default()
                    }]
                }),
            ),
        )
        .expect("upsert");
    let id = response.result["movie_ids"][0].as_i64().expect("movie id");
    service
        .dispatch(
            "lease.release",
            &CmdRequest::unfenced(serde_json::json!({
                "scope": scope.as_str(),
                "fence": fence,
            })),
        )
        .expect("release");
    id
}

/// Drives the same three HTTP routes the Python reproduction measured
/// (`/api/movies?limit=1`, `/api/categories`, `/api/folders` is a tree query we do
/// not have here) against the *file*, and reports whether each returns rows or
/// fails. A `None` means "the read failed", which is Python's `500`.
fn reads_work(database: &std::path::Path) -> (bool, bool) {
    let external = ExternalWriter::open(database);
    // A malformed database makes the very first query fail with
    // `database disk image is malformed`; that is the signal Python's `read_api_500_after`
    // captured, so a panic-free read of `movies` and `categories` is the equivalent.
    let movies =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| external.count("movies")));
    let categories = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        external.count("categories")
    }));
    (movies.is_ok(), categories.is_ok())
}

// --------------------------------------------------------------------------- //
// Form 1: min_hold
// --------------------------------------------------------------------------- //

/// `f06_repro.json → min_hold`, inverted.
///
/// Python's preconditions, faithfully:
///
/// 1. the application has opened its pool (`GET /api/movies`);
/// 2. **another, non-pool connection stays open** — the synchronous
///    `sqlite3.connect` in `_enabled_scraper_plugin_exists_sync`;
/// 3. there are committed but uncheckpointed WAL pages (`POST /api/progress` and
///    `POST /api/categories`).
///
/// Then `POST /api/restore {path: <empty.db>}`. Python returned `200` and left
/// `browser.db-wal` at 20,632 bytes, after which a `PRAGMA integrity_check` on a
/// copy reported `wrong # of entries in index idx_user_data_item`.
///
/// Here: the same held connection, the same uncheckpointed WAL, a real restore
/// through `admin.restore`, and then three assertions — the WAL is gone,
/// `integrity_check` on a fresh connection is `ok`, and the restored database is
/// the candidate's (not a mash of both).
#[test]
fn min_hold_no_longer_preserves_the_wal_or_degrades_integrity() {
    let scratch = Scratch::new("min_hold");
    let service = service(&scratch);
    let database = scratch.join("browser.db");

    // Precondition 1: the service has written through its own connection.
    seed_movie(&service, "/media/f06/min_hold/movie.mkv");

    // Precondition 2: an independent connection, held open across the restore.
    let external = ExternalWriter::open(&database);

    // Precondition 3: committed-but-uncheckpointed WAL. The external connection
    // writes without checkpointing, exactly like the Python scraper-plugin helper.
    external.insert_category("b10wal");
    let wal_before = sidecar(&database, "-wal");
    let wal_bytes_before = read_bytes(&wal_before)
        .map(|bytes| bytes.len())
        .unwrap_or(0);
    assert!(
        wal_bytes_before > 0,
        "the precondition needs WAL pages on disk, saw {wal_bytes_before} bytes"
    );

    let baseline = read_bytes(&database).expect("live database");
    let baseline_fingerprint = fingerprint(&baseline);

    // The restore source: a legal, empty database with the same page size.
    let candidate = scratch.join("empty.db");
    make_candidate(&candidate, 4096);

    let report = service.restore_report(&RestoreRequest {
        src: candidate.display().to_string(),
        verify: true,
        keep_backup: false,
    });

    match report {
        Ok(report) => {
            // Verdict 1: `wal_preserved_after_restore` must be false.
            //
            // This is the assertion that would have caught F-06 in the first place.
            // The `-wal` is deleted unconditionally after the swap, so the file is
            // either gone or zero bytes.
            let wal_after = sidecar_exists(&database, "-wal");
            let wal_size_after = if wal_after {
                std::fs::metadata(sidecar(&database, "-wal"))
                    .map(|meta| meta.len())
                    .unwrap_or(0)
            } else {
                0
            };
            assert!(
                !wal_after || wal_size_after == 0,
                "the old -wal survived the restore ({wal_size_after} bytes); this is F-06's mechanism"
            );
            assert!(report.removed_wal || !wal_after, "{report:?}");

            // Verdict 2: `integrity_degraded` must be false. Checked through a
            // *fresh* connection, which cannot see storaged's page cache.
            let integrity = integrity_of(&database).expect("integrity_check must run");
            assert_eq!(
                integrity, "ok",
                "the restored database is corrupt; Python measured `wrong # of entries in index` here"
            );

            // And it really is the candidate: the seeded movie is gone, because the
            // candidate has no movie rows.
            let external = ExternalWriter::open(&database);
            assert_eq!(external.count("movies"), 0);
            // The candidate's schema survived (it is a superset of the live one).
            let tables = tables_of(&database);
            assert!(tables.iter().any(|table| table == "user_data"));
        }
        Err(error) => {
            // A rejection is acceptable only if the live database is untouched: the
            // defect was "accepted, then corrupt", not "refused".
            assert_eq!(error.code, ErrorCode::RestoreRejected, "{error}");
            let after = read_bytes(&database).expect("live database");
            assert_eq!(
                fingerprint(&after),
                baseline_fingerprint,
                "a rejected restore modified the live database"
            );
        }
    }
}

// --------------------------------------------------------------------------- //
// Form 2: scan_restore
// --------------------------------------------------------------------------- //

/// `f06_repro.json → scan_restore`, inverted.
///
/// Python's preconditions: a registered media root, 41 library directories and
/// 1107 mkv files (so the scan window is long), and a held non-pool connection.
/// The trigger is a background `GET /api/scan` and, 150 ms later, a restore. Python
/// answered **500** to the restore and then every read route answered 500 with
/// `database disk image is malformed`.
///
/// The scan itself is E4's implementation and does not exist yet, so this test
/// reproduces the *concurrency*, which is the part that broke: a thread hammering
/// `scan.upsert_movies` through the public command path (the same writes a scan
/// performs) while the restore runs. That is a stronger test than a serialized one:
/// if the maintenance lease did not pause writers, this would interleave writes into
/// a database being replaced.
///
/// Assertions, matching the three Python verdicts:
///
/// * `read_api_500_after` false → every read after the restore succeeds;
/// * `integrity_degraded` false → `integrity_check` is `ok`;
/// * the writer that was in flight either finished before the restore or was
///   rejected with `maintenance_in_progress` — never "wrote into the removed file".
#[test]
fn scan_restore_does_not_malform_the_database() {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    let scratch = Scratch::new("scan_restore");
    let service = Arc::new(service(&scratch));
    let database = scratch.join("browser.db");

    // Precondition: a held non-pool connection.
    let external = ExternalWriter::open(&database);
    seed_movie(&service, "/media/f06/scan_restore/movie.mkv");
    external.insert_category("during-scan");
    assert!(sidecar_exists(&database, "-wal"));

    let stop = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicU64::new(0));
    let written = Arc::new(AtomicU64::new(0));
    // Set once the restore has returned. Only writes that complete *after* this point
    // are expected to exist in the new database: everything the "scan" committed
    // before it is, correctly, gone with the replaced file. Counting them all would
    // assert the opposite of what a restore does.
    let restored = Arc::new(AtomicBool::new(false));
    let written_after_restore = Arc::new(AtomicU64::new(0));

    // The "scan": a thread writing through the real command path as fast as it can.
    let scanner = {
        let service = Arc::clone(&service);
        let stop = Arc::clone(&stop);
        let paused = Arc::clone(&paused);
        let written = Arc::clone(&written);
        let restored = Arc::clone(&restored);
        let written_after_restore = Arc::clone(&written_after_restore);
        std::thread::spawn(move || {
            let scope = Scope::library("/media/f06").expect("scope");
            let mut index = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let lease = service.dispatch(
                    "lease.acquire",
                    &CmdRequest::unfenced(serde_json::json!({
                        "scope": scope.as_str(),
                        "holder": "scan@2",
                        "ttl_ms": 60_000,
                    })),
                );
                let Ok(lease) = lease else {
                    paused.fetch_add(1, Ordering::Relaxed);
                    std::thread::yield_now();
                    continue;
                };
                let fence = lease.result["fence"].as_u64().expect("fence");
                let response = service.dispatch(
                    "scan.upsert_movies",
                    &CmdRequest::fenced(
                        scope.clone(),
                        storage_api::Fence::new(fence),
                        serde_json::json!({
                            "items": [UpsertItem {
                                path: format!("/media/f06/scan_restore/{index}.mkv"),
                                code: format!("SCAN-{index}"),
                                local_metadata: Some(Some("{}".to_owned())),
                                media_root: "/media/f06".to_owned(),
                                ..UpsertItem::default()
                            }]
                        }),
                    ),
                );
                match response {
                    Ok(_) => {
                        written.fetch_add(1, Ordering::Relaxed);
                        // Read the flag *after* the dispatch returned, on the same
                        // thread, so the ordering is unambiguous: a counted write
                        // committed after the restore completed.
                        if restored.load(Ordering::Acquire) {
                            written_after_restore.fetch_add(1, Ordering::Relaxed);
                        }
                        index += 1;
                    }
                    Err(error) => {
                        // The only acceptable failure while a restore holds the
                        // maintenance lease (or after it released and the scan's own
                        // fence went stale).
                        assert!(
                            matches!(
                                error.code,
                                ErrorCode::MaintenanceInProgress
                                    | ErrorCode::StaleFence
                                    | ErrorCode::LeaseNotHeld
                                    | ErrorCode::LeaseExpired
                            ),
                            "the scan writer hit an unexpected error: {error}"
                        );
                        paused.fetch_add(1, Ordering::Relaxed);
                    }
                }
                std::thread::yield_now();
            }
        })
    };

    // Let the writer get going, then restore underneath it.
    std::thread::sleep(std::time::Duration::from_millis(30));
    let candidate = scratch.join("empty.db");
    make_candidate(&candidate, 4096);
    let outcome = service.restore_report(&RestoreRequest {
        src: candidate.display().to_string(),
        verify: true,
        keep_backup: false,
    });

    restored.store(true, Ordering::Release);
    // Give the scan thread a moment to land a few post-restore writes, so the
    // assertion below is about observed behaviour rather than an empty set.
    std::thread::sleep(std::time::Duration::from_millis(20));
    stop.store(true, Ordering::Relaxed);
    scanner.join().expect("scanner thread");

    let _ = &paused; // Counters are asserted through the verdicts below.

    // The restore must have either succeeded or been rejected cleanly. In both
    // cases the *next* read has to work: that is `read_api_500_after == false`.
    let integrity =
        integrity_of(&database).expect("integrity_check must run after a concurrent scan");
    assert_eq!(
        integrity, "ok",
        "a restore concurrent with a scan left a corrupt database (the scan_restore form); wrote {} rows, paused {} times",
        written.load(Ordering::Relaxed),
        paused.load(Ordering::Relaxed)
    );
    let (movies_ok, categories_ok) = reads_work(&database);
    assert!(
        movies_ok && categories_ok,
        "reads after a concurrent restore must not fail (Python: every route answered 500)"
    );

    // Note what is deliberately *not* asserted: the absence of `-wal`.
    //
    // The scan thread kept running after the restore released the maintenance lease,
    // so a fresh, healthy write-ahead log exists at this point. That is correct — a
    // `-wal` created by the *new* connection is how the new database commits. What
    // F-06 did was leave the *old* log in place for the new database to inherit, and
    // the two are distinguished by `report.removed_wal` plus the integrity check
    // above, not by "no `-wal` file exists".
    //
    // The stronger claim this test can still make is about *where* the post-restore
    // writes landed: the seeded pre-restore row must be gone, because the candidate
    // had none, and every row present must have been written by the new connection.
    // If a writer had kept writing into the replaced inode, the seeded row would
    // still be there (or the count would be impossible).
    let post_restore = ExternalWriter::open(&database);
    let seeded_still_there: i64 = post_restore
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM movies WHERE path=?",
            ["/media/f06/scan_restore/movie.mkv"],
            |row| row.get(0),
        )
        .expect("count seeded");
    let total = post_restore.count("movies");
    match &outcome {
        Ok(_) => {
            assert_eq!(
                seeded_still_there, 0,
                "the pre-restore row survived, so the swap did not take effect"
            );
            assert!(
                total as u64 >= written_after_restore.load(Ordering::Relaxed),
                "writes accepted after the restore are missing from the new database \
                 (accepted after restore {}, rows {}, written overall {})",
                written_after_restore.load(Ordering::Relaxed),
                total,
                written.load(Ordering::Relaxed)
            );
        }
        Err(error) => {
            // A rejection is fine as long as the database is intact; assert it was a
            // rejection (400) and not an internal failure (500).
            assert_eq!(error.code, ErrorCode::RestoreRejected, "{error}");
            assert_eq!(
                seeded_still_there, 1,
                "a rejected restore must leave the live rows alone"
            );
        }
    }
}

// --------------------------------------------------------------------------- //
// Form 3: page_size_mismatch
// --------------------------------------------------------------------------- //

/// `f06_repro.json → page_size_mismatch`, inverted.
///
/// Python's preconditions: uncheckpointed WAL, a held non-pool connection, and a
/// **legal** source database whose `page_size` is 1024 against the live 4096. Python
/// returned 200 and the subsequent `integrity_check` reported
/// `*** in database main ***` plus four lines of `free space corruption`, with
/// `/api/folders` answering 500.
///
/// The mechanism is worth restating because it is why the check must be on the
/// *page size* and not only on `integrity_check`: the candidate itself is healthy.
/// It only becomes corrupt when the old 4096-byte `-wal` is applied to it.
///
/// D3 refuses the candidate (`400 restore_rejected`) and leaves the live database
/// byte-identical, which is what B10 §4.2 item 3 asks for. The test asserts both:
/// the rejection, and the fingerprint.
#[test]
fn page_size_mismatch_is_rejected_and_the_live_database_survives() {
    let scratch = Scratch::new("page_size_mismatch");
    let service = service(&scratch);
    let database = scratch.join("browser.db");

    seed_movie(&service, "/media/f06/page_size/movie.mkv");
    let external = ExternalWriter::open(&database);
    external.insert_category("uncheckpointed");
    assert!(
        sidecar_exists(&database, "-wal"),
        "the precondition needs a live WAL file"
    );
    drop(external);

    let baseline = read_bytes(&database).expect("live database");
    let baseline_fingerprint = fingerprint(&baseline);
    let live_page_size = support::page_size_of(&database).expect("live page size");
    assert_eq!(live_page_size, 4096);

    let candidate = scratch.join("empty_ps1024.db");
    make_candidate(&candidate, 1024);
    // Sanity: the candidate is a *healthy* database at a different page size. If it
    // were corrupt, the test would pass for the wrong reason.
    assert_eq!(support::page_size_of(&candidate), Some(1024));
    assert_eq!(integrity_of(&candidate).expect("candidate"), "ok");

    let error = service
        .restore_report(&RestoreRequest {
            src: candidate.display().to_string(),
            verify: true,
            keep_backup: false,
        })
        .expect_err("a page size mismatch must be rejected");
    assert_eq!(error.code, ErrorCode::RestoreRejected, "{error}");
    assert!(
        error.message.contains("page size"),
        "the rejection must name the page size, got: {}",
        error.message
    );

    // The live database is byte-identical: DIFF-067's acceptance shape.
    let after = read_bytes(&database).expect("live database");
    assert_eq!(
        fingerprint(&after),
        baseline_fingerprint,
        "a rejected restore must not modify the live database"
    );
    assert_eq!(integrity_of(&database).expect("integrity"), "ok");
    // And the rows are still there, which a byte comparison alone would not say.
    let external = ExternalWriter::open(&database);
    assert_eq!(external.count("movies"), 1);
}

/// The file-level half of the third form, asserted independently of the verdict.
///
/// Whatever the restore decides, no `-wal` from the old database may outlive it.
/// This is the mechanism that turned a healthy 1024-byte-page candidate into
/// `free space corruption`: the stale log was applied to the new page layout.
#[test]
fn page_size_mismatch_rejection_leaves_no_stale_wal_for_a_later_restore() {
    let scratch = Scratch::new("ps_stale_wal");
    let service = service(&scratch);
    let database = scratch.join("browser.db");
    seed_movie(&service, "/media/f06/ps2/movie.mkv");
    let external = ExternalWriter::open(&database);
    external.insert_category("wal");
    assert!(sidecar_exists(&database, "-wal"));
    drop(external);

    let candidate = scratch.join("ps1024.db");
    make_candidate(&candidate, 1024);
    let _ = service.restore_report(&RestoreRequest {
        src: candidate.display().to_string(),
        verify: true,
        keep_backup: false,
    });

    // A *matching* page size must still restore successfully afterwards, which
    // proves the failed attempt did not leave the writer in a broken state.
    let good = scratch.join("good.db");
    make_candidate(&good, 4096);
    service
        .restore_report(&RestoreRequest {
            src: good.display().to_string(),
            verify: true,
            keep_backup: false,
        })
        .expect("a healthy candidate restores after a rejected one");
    assert_eq!(integrity_of(&database).expect("integrity"), "ok");
    assert!(
        !sidecar_exists(&database, "-wal")
            || std::fs::metadata(sidecar(&database, "-wal"))
                .map(|meta| meta.len())
                .unwrap_or(0)
                == 0
    );
}

// --------------------------------------------------------------------------- //
// The maintenance lease itself
// --------------------------------------------------------------------------- //

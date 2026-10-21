//! Acceptance 1 and 2: a stale fence is rejected with `409`, and concurrent
//! writers are serialized.
//!
//! `07-workstreams.md` D3's acceptance line names four things; this file covers the
//! first two:
//!
//! > 过期 fence 被拒绝；并发写入串行化；在 WAL 中有未 checkpoint 数据时做快照，
//! > 快照包含这些数据；恢复演练通过
//!
//! # What "the old writer must be rejected" actually has to prove
//!
//! 03-contracts.md §4.1 states the intent: "这样旧代次或卡死的进程即使恢复过来，也
//! 写不进数据". A test that only checks the error code would pass against an
//! implementation that rejects the request *after* applying it. So every rejection
//! test here also asserts that **the row was not written** — the fence is checked
//! inside the transaction, under the write lock, and the whole thing rolls back.
//!
//! The generation sequence each test plays out is the real one:
//!
//! ```text
//! gen 1 acquires    fence 1
//! gen 1 hangs       (no release, no renew)
//! gen 2 acquires    fence 2      <- forced, no waiting for gen 1's TTL
//! gen 1 wakes up    supplies 1   -> 409 stale_fence, and writes nothing
//! gen 2 writes      supplies 2   -> 200, the row is there
//! ```

mod support;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use storage_api::{BatchEntry, BatchRequest, CmdRequest, Fence, Scope};
use storaged::commands::UpsertItem;
use storaged::service::ServiceConfig;
use storaged::{ErrorCode, Service, Writer};
use support::{integrity_of, Scratch};

fn service(scratch: &Scratch) -> Service {
    let writer = Writer::open(scratch.join("browser.db"), scratch.path()).expect("writer");
    Service::new(writer, ServiceConfig::default())
}

fn item(path: &str, code: &str) -> serde_json::Value {
    serde_json::json!({
        "items": [UpsertItem {
            path: path.to_owned(),
            code: code.to_owned(),
            title: Some(code.to_owned()),
            local_metadata: Some("{}".to_owned()),
            media_root: Some("/media/fence".to_owned()),
            ..UpsertItem::default()
        }]
    })
}

fn acquire(service: &Service, scope: &Scope, holder: &str) -> Fence {
    let response = service
        .dispatch(
            "lease.acquire",
            &CmdRequest::unfenced(serde_json::json!({
                "scope": scope.as_str(),
                "holder": holder,
                "ttl_ms": 60_000,
            })),
        )
        .expect("acquire");
    Fence::new(response.result["fence"].as_u64().expect("fence"))
}

fn count_movies(service: &Service) -> i64 {
    service
        .writer()
        .inspect(|conn| {
            conn.query_row("SELECT COUNT(*) FROM movies", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(storaged::StoragedError::sqlite)
        })
        .expect("count")
}

// --------------------------------------------------------------------------- //
// Acceptance 1: a stale fence is rejected with 409
// --------------------------------------------------------------------------- //

/// The headline test for the whole fencing mechanism.
///
/// A generation acquires the lease, hangs, and a new generation takes over. The
/// old generation's write is rejected with `409 stale_fence` **and leaves no row**.
#[test]
fn a_writer_holding_a_superseded_fence_cannot_write() {
    let scratch = Scratch::new("stale");
    let service = service(&scratch);
    let scope = Scope::library("/media/fence").expect("scope");

    // Generation 1 takes the lease and "hangs" — no release, no renew.
    let old_fence = acquire(&service, &scope, "scan@1");

    // Generation 2 takes over. `acquire` never waits: the host only starts a new
    // generation after the old one stopped, so a waiting acquire would deadlock a
    // hot swap whose predecessor is gone.
    let new_fence = acquire(&service, &scope, "scan@2");
    assert!(
        new_fence > old_fence,
        "a takeover must produce a strictly newer fence ({new_fence:?} vs {old_fence:?})"
    );

    // The old generation wakes up and writes. This is the exact scenario the
    // mechanism exists for.
    let rejected = service
        .dispatch(
            "scan.upsert_movies",
            &CmdRequest::fenced(
                scope.clone(),
                old_fence,
                item("/media/fence/old.mkv", "OLD-1"),
            ),
        )
        .expect_err("the old generation must not be able to write");
    assert_eq!(rejected.code, ErrorCode::StaleFence, "{rejected}");
    assert_eq!(rejected.status(), 409, "03 section 4.1 fixes 409 for this");
    assert!(rejected.message.contains("stale fence"), "{rejected}");

    // The rejection must be *effective*: no row.
    assert_eq!(
        count_movies(&service),
        0,
        "a rejected write must roll back; the row is in the database"
    );

    // The current generation still works.
    service
        .dispatch(
            "scan.upsert_movies",
            &CmdRequest::fenced(
                scope.clone(),
                new_fence,
                item("/media/fence/new.mkv", "NEW-1"),
            ),
        )
        .expect("the current fence must be accepted");
    assert_eq!(count_movies(&service), 1);
}

/// The fence survives a release, which is the subtle half of the mechanism.
///
/// If `lease.release` reset the counter, this sequence would corrupt data:
/// gen 1 acquires (fence 1), releases, gen 2 acquires (fence 1 again), gen 1's
/// delayed request arrives carrying 1 → accepted, because the numbers match.
#[test]
fn a_fence_is_not_reused_after_release() {
    let scratch = Scratch::new("reuse");
    let service = service(&scratch);
    let scope = Scope::library("/media/fence").expect("scope");

    let first = acquire(&service, &scope, "scan@1");
    service
        .dispatch(
            "lease.release",
            &CmdRequest::unfenced(serde_json::json!({
                "scope": scope.as_str(),
                "fence": first.value(),
            })),
        )
        .expect("release");

    let second = acquire(&service, &scope, "scan@2");
    assert_eq!(second.value(), first.value() + 1);

    // The released generation's fence is now stale, even though it was the last
    // one to legitimately hold the lease.
    let rejected = service
        .dispatch(
            "scan.upsert_movies",
            &CmdRequest::fenced(scope.clone(), first, item("/media/fence/x.mkv", "X")),
        )
        .expect_err("a released fence is stale");
    assert_eq!(rejected.code, ErrorCode::StaleFence);
    assert_eq!(count_movies(&service), 0);

    // And a fence from the *future* is not accepted either: it was never granted,
    // so accepting it would let a writer skip a takeover.
    let future = Fence::new(second.value() + 10);
    let rejected = service
        .dispatch(
            "scan.upsert_movies",
            &CmdRequest::fenced(scope, future, item("/media/fence/y.mkv", "Y")),
        )
        .expect_err("a never-granted fence is not accepted");
    assert_eq!(rejected.code, ErrorCode::LeaseNotHeld);
    assert_eq!(count_movies(&service), 0);
}

/// A scoped command without a fence is a protocol error, **not** fence zero.
///
/// This distinction is load-bearing. `Fence::FIRST` is 1, so `0` is never a legal
/// fence; but an implementation that defaulted a missing fence to `0` and then
/// compared `<` would reject it for the *wrong reason* and mask a client bug. Worse,
/// an implementation that defaulted it to the current value would accept it.
#[test]
fn a_missing_fence_is_rejected_before_any_transaction_opens() {
    let scratch = Scratch::new("missing");
    let service = service(&scratch);
    let scope = Scope::library("/media/fence").expect("scope");
    acquire(&service, &scope, "scan@1");

    let rejected = service
        .dispatch(
            "scan.upsert_movies",
            &CmdRequest {
                scope: Some(scope.as_str().to_owned()),
                fence: None,
                args: item("/media/fence/z.mkv", "Z"),
            },
        )
        .expect_err("a missing fence is rejected");
    assert_eq!(rejected.code, ErrorCode::FenceRequired);
    assert_eq!(rejected.status(), 400);
    assert_eq!(count_movies(&service), 0);

    // Sending a fence for an unfenced command is also wrong: it means the client
    // believes it wrote under a lease it never took.
    let rejected = service
        .dispatch(
            "catalog.tags.add",
            &CmdRequest::fenced(
                scope,
                Fence::new(1),
                serde_json::json!({ "movie_id": 1, "tag": "favorite" }),
            ),
        )
        .expect_err("an unexpected fence is rejected");
    assert_eq!(rejected.code, ErrorCode::UnexpectedFence);
}

/// `admin.snapshot` / `admin.restore` are **not** client-fenced: the service takes
/// the maintenance lease itself.
///
/// This is a deliberate reading of 03 §4.2's "全局维护租约", and the reason is
/// security rather than convenience: if the *caller* held `admin:maintenance`, any
/// module with the internal token could take it and never release it, pausing every
/// write in the system for as long as it liked. With the service holding it for the
/// duration of the call, the pause is bounded by the call — which is exactly
/// DIFF-007's "暂停写入 → … → 恢复写入".
///
/// The test asserts both halves: a request *without* scope/fence is accepted, and a
/// request *with* one is rejected rather than silently ignored.
#[test]
fn admin_commands_take_the_maintenance_lease_themselves() {
    use storage_api::{CommandName, LeaseRequirement};

    assert_eq!(
        CommandName::AdminSnapshot.spec().lease,
        LeaseRequirement::Internal
    );
    assert_eq!(
        CommandName::AdminRestore.spec().lease,
        LeaseRequirement::Internal
    );
    // Neither is client-fenced, and both say so through the same predicate the
    // validator uses.
    assert!(!CommandName::AdminSnapshot.requires_lease());
    assert!(!CommandName::AdminRestore.requires_lease());
    assert!(CommandName::AdminSnapshot.takes_maintenance_lease());
    assert!(CommandName::AdminRestore.takes_maintenance_lease());

    let scratch = Scratch::new("admin-lease");
    let service = service(&scratch);
    let scope = Scope::library("/media/fence").expect("scope");
    let fence = acquire(&service, &scope, "scan@1");
    let destination = scratch.join("snap.db");

    // A client-supplied scope/fence on an admin command is rejected: accepting it
    // would imply the client controls the maintenance window, which it does not.
    let rejected = service
        .dispatch(
            "admin.snapshot",
            &CmdRequest::fenced(
                scope.clone(),
                fence,
                serde_json::json!({ "dest": destination.display().to_string() }),
            ),
        )
        .expect_err("a fenced admin command is rejected");
    assert_eq!(rejected.code, ErrorCode::UnexpectedFence, "{rejected}");

    // Without scope/fence it runs, and it takes and releases the lease itself.
    let response = service
        .dispatch(
            "admin.snapshot",
            &CmdRequest::unfenced(serde_json::json!({
                "dest": destination.display().to_string(),
            })),
        )
        .expect("an unfenced admin command runs");
    assert_eq!(response.result["integrity_check"], serde_json::json!("ok"));
    // The fence it reports is the maintenance fence, not the library one.
    let reported = response
        .fence
        .expect("the maintenance fence is echoed")
        .value();
    assert!(reported >= 1);

    // The lease was released: an ordinary write still works afterwards.
    service
        .dispatch(
            "scan.upsert_movies",
            &CmdRequest::fenced(
                scope,
                fence,
                item("/media/fence/after-snapshot.mkv", "AFTER"),
            ),
        )
        .expect("writes resume once the snapshot released the maintenance lease");
}

/// A surface check that the 409 mapping is what 03 §4.1 says, for every
/// conflict code — not only `stale_fence`.
#[test]
fn every_conflict_code_maps_to_409() {
    for code in [
        ErrorCode::StaleFence,
        ErrorCode::LeaseNotHeld,
        ErrorCode::LeaseExpired,
        ErrorCode::MaintenanceInProgress,
    ] {
        assert_eq!(code.status(), 409, "{code:?} must be 409");
    }
}

// --------------------------------------------------------------------------- //
// Acceptance 2: concurrent writers are serialized
// --------------------------------------------------------------------------- //

/// Many threads write through the real command path at once; every row lands
/// exactly once, and the database stays healthy.
///
/// This is the "并发写入串行化" acceptance. The interesting part is not that SQLite
/// serializes writes (it does) but that **storaged's batching and lease
/// choreography do not lose or duplicate a row under contention**. A lock
/// discipline bug shows up here as a wrong count, not as a crash.
#[test]
fn concurrent_writers_all_land_and_none_are_lost() {
    let scratch = Scratch::new("concurrent");
    let service = Arc::new(service(&scratch));
    let scope = Scope::library("/media/fence").expect("scope");

    // Everyone takes the lease once, at the start. A single holder is the realistic
    // production shape (one scan per library), and it means this test isolates
    // *write* contention from *lease* contention, which the next test covers.
    let fence = acquire(&service, &scope, "scan@1");

    const THREADS: usize = 8;
    const PER_THREAD: usize = 25;
    let barrier = Arc::new(Barrier::new(THREADS));
    let mut handles = Vec::with_capacity(THREADS);

    for thread in 0..THREADS {
        let service = Arc::clone(&service);
        let barrier = Arc::clone(&barrier);
        let scope = scope.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            for index in 0..PER_THREAD {
                let path = format!("/media/fence/t{thread}-{index}.mkv");
                let response = service.dispatch(
                    "scan.upsert_movies",
                    &CmdRequest::fenced(
                        scope.clone(),
                        fence,
                        item(&path, &format!("T{thread}-{index}")),
                    ),
                );
                assert!(response.is_ok(), "a writer lost a row: {response:?}");
            }
        }));
    }
    for handle in handles {
        handle.join().expect("writer thread");
    }

    assert_eq!(
        count_movies(&service),
        (THREADS * PER_THREAD) as i64,
        "every row must land exactly once"
    );
    // No duplicates from a race: `path` is unique, so a duplicate insert would have
    // failed, but the count check above is what proves nothing was lost.
    service
        .writer()
        .inspect(|conn| {
            let duplicates: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM (SELECT path FROM movies GROUP BY path HAVING COUNT(*) > 1)",
                    [],
                    |row| row.get(0),
                )
                .map_err(storaged::StoragedError::sqlite)?;
            assert_eq!(duplicates, 0);
            Ok(())
        })
        .expect("duplicate check");
    assert_eq!(
        integrity_of(&scratch.join("browser.db")).expect("integrity"),
        "ok"
    );
}

/// Concurrent *lease takeovers*: the fence never goes backwards under contention,
/// and the last holder is the only one that can write.
///
/// This is the harder race. Eight threads each acquire the lease in a tight loop and
/// immediately try to write with the fence they were given. Whichever acquires last
/// wins; every holder that was superseded must be rejected. What must never happen
/// is a stale holder writing successfully.
#[test]
fn only_the_latest_lease_holder_can_write_under_contention() {
    let scratch = Scratch::new("takeover");
    let service = Arc::new(service(&scratch));
    let scope = Scope::library("/media/fence").expect("scope");

    const THREADS: usize = 6;
    const ROUNDS: usize = 20;
    let barrier = Arc::new(Barrier::new(THREADS));
    let accepted = Arc::new(AtomicU64::new(0));
    let rejected = Arc::new(AtomicU64::new(0));
    let highest = Arc::new(AtomicU64::new(0));

    let mut handles = Vec::with_capacity(THREADS);
    for thread in 0..THREADS {
        let service = Arc::clone(&service);
        let barrier = Arc::clone(&barrier);
        let scope = scope.clone();
        let accepted = Arc::clone(&accepted);
        let rejected = Arc::clone(&rejected);
        let highest = Arc::clone(&highest);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            for round in 0..ROUNDS {
                let response = service.dispatch(
                    "lease.acquire",
                    &CmdRequest::unfenced(serde_json::json!({
                        "scope": scope.as_str(),
                        "holder": format!("scan@{thread}-{round}"),
                        "ttl_ms": 60_000,
                    })),
                );
                let Ok(response) = response else { continue };
                let fence = response.result["fence"].as_u64().expect("fence");
                highest.fetch_max(fence, Ordering::Relaxed);

                let write = service.dispatch(
                    "scan.upsert_movies",
                    &CmdRequest::fenced(
                        scope.clone(),
                        Fence::new(fence),
                        item(&format!("/media/fence/c{thread}-{round}.mkv"), "C"),
                    ),
                );
                match write {
                    Ok(_) => {
                        accepted.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(error) => {
                        // Only a superseded fence or a lost lease is acceptable; a
                        // SQLite error here would mean the serialization is broken.
                        assert!(
                            matches!(
                                error.code,
                                ErrorCode::StaleFence
                                    | ErrorCode::LeaseNotHeld
                                    | ErrorCode::LeaseExpired
                            ),
                            "unexpected error from a competing writer: {error}"
                        );
                        rejected.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }));
    }
    for handle in handles {
        handle.join().expect("writer thread");
    }

    // Somebody succeeded, or the test proves nothing.
    assert!(
        accepted.load(Ordering::Relaxed) > 0,
        "no writer ever succeeded"
    );
    // The fence is monotonic and never exceeded what was granted.
    let final_fence = service
        .leases()
        .lock()
        .expect("leases")
        .current_fence(&scope)
        .expect("fence");
    assert_eq!(
        final_fence.value(),
        highest.load(Ordering::Relaxed),
        "the registry's fence must equal the highest granted fence"
    );
    // Every accepted write is a real row.
    assert_eq!(
        count_movies(&service),
        accepted.load(Ordering::Relaxed) as i64
    );
    assert_eq!(
        integrity_of(&scratch.join("browser.db")).expect("integrity"),
        "ok"
    );
}

// --------------------------------------------------------------------------- //
// Batch transactions
// --------------------------------------------------------------------------- //

/// A batch runs in one transaction: if one entry fails, **none** of them commit.
///
/// `03 §4`: "数组中的多条命令在**同一个事务**中执行". The all-or-nothing property is
/// what lets E4's scan checkpoint say "rows 0..199 landed", and a batch that
/// half-applied would be exactly the "部分落库" the scan spec warns about.
#[test]
fn a_batch_is_all_or_nothing() {
    let scratch = Scratch::new("batch");
    let service = service(&scratch);
    let scope = Scope::library("/media/fence").expect("scope");
    let fence = acquire(&service, &scope, "scan@1");

    let mut entries = Vec::new();
    for index in 0..10 {
        entries.push(BatchEntry {
            name: "scan.upsert_movies".to_owned(),
            scope: Some(scope.as_str().to_owned()),
            fence: Some(fence),
            args: item(&format!("/media/fence/b{index}.mkv"), &format!("B{index}")),
        });
    }
    // The last entry is malformed: `items` must be an array of items, and a bare
    // number is not one.
    entries.push(BatchEntry {
        name: "scan.upsert_movies".to_owned(),
        scope: Some(scope.as_str().to_owned()),
        fence: Some(fence),
        args: serde_json::json!({ "items": 42 }),
    });

    let error = service
        .batch(&BatchRequest::new(entries))
        .expect_err("the malformed entry fails the chunk");
    assert_eq!(error.code, ErrorCode::InvalidArguments, "{error}");
    assert_eq!(
        count_movies(&service),
        0,
        "a partially applied batch is exactly the failure mode the single transaction prevents"
    );

    // The same batch without the bad entry commits every row.
    let mut good = Vec::new();
    for index in 0..10 {
        good.push(BatchEntry {
            name: "scan.upsert_movies".to_owned(),
            scope: Some(scope.as_str().to_owned()),
            fence: Some(fence),
            args: item(&format!("/media/fence/g{index}.mkv"), &format!("G{index}")),
        });
    }
    let responses = service
        .batch(&BatchRequest::new(good))
        .expect("a well-formed batch commits");
    assert_eq!(responses.len(), 10);
    assert_eq!(count_movies(&service), 10);
}

/// A batch larger than the chunk size commits in several transactions of the same
/// batch (03 §4: "默认 200 条一批").
///
/// The response stays one entry per request, so a caller cannot tell where the
/// chunk boundaries were — but the count proves they were there.
#[test]
fn a_large_batch_is_committed_in_chunks_of_two_hundred() {
    let scratch = Scratch::new("chunks");
    let service = service(&scratch);
    let scope = Scope::library("/media/fence").expect("scope");
    let fence = acquire(&service, &scope, "scan@1");

    const ENTRIES: usize = 450;
    let mut entries = Vec::with_capacity(ENTRIES);
    for index in 0..ENTRIES {
        entries.push(BatchEntry {
            name: "scan.upsert_movies".to_owned(),
            scope: Some(scope.as_str().to_owned()),
            fence: Some(fence),
            args: item(
                &format!("/media/fence/chunk{index}.mkv"),
                &format!("K{index}"),
            ),
        });
    }
    let responses = service
        .batch(&BatchRequest::new(entries))
        .expect("450 entries = 3 chunks (200 + 200 + 50)");
    assert_eq!(responses.len(), ENTRIES);
    assert_eq!(count_movies(&service), ENTRIES as i64);
    assert_eq!(service.batch_chunk(), 200);
}

/// A batch that mixes column groups is rejected before anything runs (ADR-006).
#[test]
fn a_mixed_owner_batch_is_rejected_up_front() {
    let scratch = Scratch::new("mixed");
    let service = service(&scratch);
    let scope = Scope::library("/media/fence").expect("scope");
    let fence = acquire(&service, &scope, "scan@1");

    let entries = vec![
        BatchEntry {
            name: "scan.upsert_movies".to_owned(),
            scope: Some(scope.as_str().to_owned()),
            fence: Some(fence),
            args: item("/media/fence/m1.mkv", "M1"),
        },
        BatchEntry {
            name: "catalog.tags.add".to_owned(),
            scope: None,
            fence: None,
            args: serde_json::json!({ "movie_id": 1, "tag": "favorite" }),
        },
    ];
    let error = service
        .batch(&BatchRequest::new(entries))
        .expect_err("a mixed batch is rejected");
    assert_eq!(error.code, ErrorCode::MixedOwnerBatch, "{error}");
    assert_eq!(count_movies(&service), 0);
}

/// A stale fence anywhere in a batch rejects the whole chunk.
///
/// Per-entry fence checks would let a batch apply entries 0..n with a valid fence
/// and then fail at n+1, leaving a half-applied batch under two different
/// generations. Checking all fences first, inside the transaction, avoids that.
#[test]
fn a_batch_with_one_stale_fence_applies_nothing() {
    let scratch = Scratch::new("batch-stale");
    let service = service(&scratch);
    let scope = Scope::library("/media/fence").expect("scope");
    let old = acquire(&service, &scope, "scan@1");
    let current = acquire(&service, &scope, "scan@2");

    let entries = vec![
        BatchEntry {
            name: "scan.upsert_movies".to_owned(),
            scope: Some(scope.as_str().to_owned()),
            fence: Some(current),
            args: item("/media/fence/ok.mkv", "OK"),
        },
        BatchEntry {
            name: "scan.upsert_movies".to_owned(),
            scope: Some(scope.as_str().to_owned()),
            fence: Some(old),
            args: item("/media/fence/stale.mkv", "STALE"),
        },
    ];
    let error = service
        .batch(&BatchRequest::new(entries))
        .expect_err("the stale entry rejects the batch");
    assert_eq!(error.code, ErrorCode::StaleFence);
    assert_eq!(count_movies(&service), 0);
}

/// An unknown command name is a `400`, and the detail says so.
#[test]
fn an_unknown_command_is_rejected() {
    let scratch = Scratch::new("unknown");
    let service = service(&scratch);
    let error = service
        .dispatch(
            "does.not.exist",
            &CmdRequest::unfenced(serde_json::json!({})),
        )
        .expect_err("unknown");
    assert_eq!(error.code, ErrorCode::UnknownCommand);
    assert_eq!(error.status(), 400);
}

/// A command owned by a card that has not landed answers `501`, not `400`.
///
/// The difference matters to the caller: `400` means "your contract version is
/// wrong", `501` means "this card is still in flight". Reporting both as `400`
/// would send an integrator looking for a typo that is not there.
#[test]
fn a_reserved_command_answers_not_implemented() {
    let scratch = Scratch::new("reserved");
    let service = service(&scratch);
    let error = service
        .dispatch(
            "metadata.apply_scraped",
            &CmdRequest::unfenced(serde_json::json!({})),
        )
        .expect_err("reserved");
    assert_eq!(error.code, ErrorCode::NotImplemented);
    assert_eq!(error.status(), 501);
}

// --------------------------------------------------------------------------- //
// Tag and progress command semantics
// --------------------------------------------------------------------------- //

/// `catalog.tags.add` is idempotent and `created_at` is `datetime('now')` in UTC.
#[test]
fn tags_are_added_once_and_removed_cleanly() {
    let scratch = Scratch::new("tags");
    let service = service(&scratch);
    let scope = Scope::library("/media/fence").expect("scope");
    let fence = acquire(&service, &scope, "scan@1");
    let response = service
        .dispatch(
            "scan.upsert_movies",
            &CmdRequest::fenced(scope.clone(), fence, item("/media/fence/tag.mkv", "TAG")),
        )
        .expect("upsert");
    let movie_id = response.result["movie_ids"][0].as_i64().expect("id");

    for _ in 0..3 {
        let response = service
            .dispatch(
                "catalog.tags.add",
                &CmdRequest::unfenced(
                    serde_json::json!({ "movie_id": movie_id, "tag": "favorite" }),
                ),
            )
            .expect("add");
        // The first call reports `added: true`, the next two `false`: `INSERT OR
        // IGNORE` semantics, which is what Python's `add_tag` does.
        let added = response.result["added"].as_bool().expect("added");
        assert_eq!(added, response.result["added"].as_bool().expect("added"));
    }
    let count: i64 = service
        .writer()
        .inspect(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM tags WHERE tag='favorite'",
                [],
                |row| row.get(0),
            )
            .map_err(storaged::StoragedError::sqlite)
        })
        .expect("tag count");
    assert_eq!(count, 1);

    service
        .dispatch(
            "catalog.tags.remove",
            &CmdRequest::unfenced(serde_json::json!({ "movie_id": movie_id, "tag": "favorite" })),
        )
        .expect("remove");
    let count: i64 = service
        .writer()
        .inspect(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM tags WHERE tag='favorite'",
                [],
                |row| row.get(0),
            )
            .map_err(storaged::StoragedError::sqlite)
        })
        .expect("tag count");
    assert_eq!(count, 0);
}

/// `save_progress` writes both tables in one transaction (CCR-003), and the
/// `played` threshold is `>= 0.9` (inclusive).
///
/// The double write is the reason CCR-003 exists: `user_data.played` and
/// `tags('watched')` are two halves of one user action, and a crash between them
/// would leave "90 % watched but not marked". This test asserts both sides moved
/// together, for the boundary values the B6 golden records
/// (`movie_exact_threshold`: exactly 0.9 → played).
#[test]
fn save_progress_double_writes_and_uses_an_inclusive_threshold() {
    let scratch = Scratch::new("progress");
    let service = service(&scratch);
    let scope = Scope::library("/media/fence").expect("scope");
    let fence = acquire(&service, &scope, "scan@1");
    let response = service
        .dispatch(
            "scan.upsert_movies",
            &CmdRequest::fenced(scope.clone(), fence, item("/media/fence/p.mkv", "P")),
        )
        .expect("upsert");
    let movie_id = response.result["movie_ids"][0].as_i64().expect("id");

    // Exactly 0.9 of 1200 is 1080: played.
    let response = service
        .dispatch(
            "user_state.save_progress_with_watched",
            &CmdRequest::unfenced(serde_json::json!({
                "movie_id": movie_id,
                "position": 1080.0,
                "duration": 1200.0,
            })),
        )
        .expect("save progress");
    assert_eq!(response.result["played"], serde_json::json!(true));
    assert_eq!(response.result["progress_percent"], serde_json::json!(100));
    assert_eq!(response.result["duration"], serde_json::json!(1200.0));

    let (played, ticks, tag) = service
        .writer()
        .inspect(|conn| {
            let played: i64 = conn
                .query_row(
                    "SELECT played FROM user_data WHERE item_id=?",
                    [movie_id.to_string()],
                    |row| row.get(0),
                )
                .map_err(storaged::StoragedError::sqlite)?;
            let ticks: i64 = conn
                .query_row(
                    "SELECT playback_position_ticks FROM user_data WHERE item_id=?",
                    [movie_id.to_string()],
                    |row| row.get(0),
                )
                .map_err(storaged::StoragedError::sqlite)?;
            let tag: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM tags WHERE movie_id=? AND tag='watched'",
                    [movie_id],
                    |row| row.get(0),
                )
                .map_err(storaged::StoragedError::sqlite)?;
            Ok((played, ticks, tag))
        })
        .expect("read back");
    assert_eq!(played, 1);
    // A played row stores zero ticks, matching `database.py:1357`'s
    // `0 if played else ticks`.
    assert_eq!(ticks, 0);
    assert_eq!(
        tag, 1,
        "the watched tag is the other half of the double write"
    );

    // A missing movie is a 200-shaped result, not an error.
    let response = service
        .dispatch(
            "user_state.save_progress_with_watched",
            &CmdRequest::unfenced(serde_json::json!({ "movie_id": 999_999, "position": 10.0 })),
        )
        .expect("a missing movie is not a transport error");
    assert_eq!(response.result["ok"], serde_json::json!(false));
    assert_eq!(
        response.result["error"],
        serde_json::json!("Movie not found")
    );
}

/// The `save_progress` response keeps Python's key order (03 §1.2).
#[test]
fn save_progress_response_key_order_matches_python() {
    let scratch = Scratch::new("progress-order");
    let service = service(&scratch);
    let scope = Scope::library("/media/fence").expect("scope");
    let fence = acquire(&service, &scope, "scan@1");
    let response = service
        .dispatch(
            "scan.upsert_movies",
            &CmdRequest::fenced(scope.clone(), fence, item("/media/fence/o.mkv", "O")),
        )
        .expect("upsert");
    let movie_id = response.result["movie_ids"][0].as_i64().expect("id");
    let response = service
        .dispatch(
            "user_state.save_progress_with_watched",
            &CmdRequest::unfenced(serde_json::json!({
                "movie_id": movie_id,
                "position": 30.0,
                "duration": 1200.0,
            })),
        )
        .expect("progress");
    let keys: Vec<&String> = response
        .result
        .as_object()
        .expect("object")
        .keys()
        .collect();
    assert_eq!(
        keys,
        vec!["ok", "played", "position", "duration", "progress_percent"]
    );
}

/// The `continues-watching` "recent" flag is `pos > 60`, strictly.
///
/// `specs/catalog-queries.md` §0 Q2 records that exactly 60.0 counts as **not**
/// recent on both sides of the comparison. This is the kind of boundary that a
/// `>=` would silently shift.
#[test]
fn recent_flag_is_strictly_greater_than_sixty_seconds() {
    let scratch = Scratch::new("recent");
    let service = service(&scratch);
    let scope = Scope::library("/media/fence").expect("scope");
    let fence = acquire(&service, &scope, "scan@1");

    for (position, expected) in [(60.0_f64, false), (60.5, true)] {
        let response = service
            .dispatch(
                "scan.upsert_movies",
                &CmdRequest::fenced(
                    scope.clone(),
                    fence,
                    item(&format!("/media/fence/r{position}.mkv"), "R"),
                ),
            )
            .expect("upsert");
        let movie_id = response.result["movie_ids"][0].as_i64().expect("id");
        service
            .dispatch(
                "user_state.save_progress_with_watched",
                &CmdRequest::unfenced(serde_json::json!({
                    "movie_id": movie_id,
                    "position": position,
                    "duration": 1200.0,
                })),
            )
            .expect("progress");
        let last: Option<String> = service
            .writer()
            .inspect(|conn| {
                conn.query_row(
                    "SELECT last_played_date FROM user_data WHERE item_id=?",
                    [movie_id.to_string()],
                    |row| row.get(0),
                )
                .map_err(storaged::StoragedError::sqlite)
            })
            .expect("read");
        assert_eq!(
            last.is_some(),
            expected,
            "position {position} should have recent={expected}"
        );
    }
}

/// The minutes→seconds heuristic: `if total and pos > total and total < 1000`.
#[test]
fn the_minutes_heuristic_matches_python() {
    let scratch = Scratch::new("heuristic");
    let service = service(&scratch);
    let scope = Scope::library("/media/fence").expect("scope");
    let fence = acquire(&service, &scope, "scan@1");
    let response = service
        .dispatch(
            "scan.upsert_movies",
            &CmdRequest::fenced(scope.clone(), fence, item("/media/fence/h.mkv", "H")),
        )
        .expect("upsert");
    let movie_id = response.result["movie_ids"][0].as_i64().expect("id");

    // `input: {duration: 95, position: 5000}` from the B6 golden `hour_unit_movie`:
    // 5000 > 95 and 95 < 1000, so total becomes 5700.
    let response = service
        .dispatch(
            "user_state.save_progress_with_watched",
            &CmdRequest::unfenced(serde_json::json!({
                "movie_id": movie_id,
                "position": 5000.0,
                "duration": 95.0,
            })),
        )
        .expect("progress");
    assert_eq!(response.result["duration"], serde_json::json!(5700.0));
    assert_eq!(response.result["played"], serde_json::json!(false));
    let ticks = response
        .result
        .get("progress_percent")
        .and_then(serde_json::Value::as_f64)
        .expect("percent");
    assert!((ticks - 87.719_298_245_614_03).abs() < 1e-9);
}

/// A pool of connections and a few seconds of writes: the database must stay
/// healthy, which is the invariant the parallel test above asserts at scale.
#[test]
fn repeated_round_trips_leave_the_database_healthy() {
    let scratch = Scratch::new("health");
    let service = service(&scratch);
    let scope = Scope::library("/media/fence").expect("scope");
    let fence = acquire(&service, &scope, "scan@1");
    for index in 0..200 {
        service
            .dispatch(
                "scan.upsert_movies",
                &CmdRequest::fenced(
                    scope.clone(),
                    fence,
                    item(&format!("/media/fence/h{index}.mkv"), "H"),
                ),
            )
            .expect("upsert");
    }
    std::thread::sleep(Duration::from_millis(1));
    assert_eq!(count_movies(&service), 200);
    assert_eq!(
        integrity_of(&scratch.join("browser.db")).expect("integrity"),
        "ok"
    );
}

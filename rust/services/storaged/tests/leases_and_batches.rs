//! Leases, fencing, batches and concurrent writers.

mod support;

use std::sync::{Arc, Barrier};

use serde_json::{json, Value as Json};
use storage_api::{BatchEntry, BatchRequest, CmdRequest, Fence, Scope};
use storaged::auth::Caller;
use storaged::{ErrorCode, Service, ServiceConfig, Writer};
use support::{acquire, fails, rows, run, service, Lease, Scratch};

const ROOT: &str = "/media/fence";

fn item(name: &str) -> Json {
    json!({ "path": format!("{ROOT}/{name}.mkv"), "media_root": ROOT, "code": name })
}

fn upsert(service: &Service, lease: &Lease, name: &str) -> Result<(), ErrorCode> {
    let request = lease.request(json!({ "items": [item(name)] }));
    let result = service.dispatch("scan.upsert_movies", &request);
    result.map(|_| ()).map_err(|error| error.code)
}

fn entry(lease: &Lease, args: Json) -> BatchEntry {
    BatchEntry {
        name: "scan.upsert_movies".to_owned(),
        scope: Some(lease.scope.as_str().to_owned()),
        fence: Some(lease.fence),
        args,
    }
}

fn count(service: &Service) -> usize {
    rows(service, "SELECT id FROM movies").len()
}

#[test]
fn only_the_current_lease_can_write() {
    let scratch = Scratch::new("stale");
    let service = service(&scratch);
    let old = acquire(&service, ROOT, "scan@1");
    let new = acquire(&service, ROOT, "scan@2");
    assert!(new.fence > old.fence);
    assert_eq!(upsert(&service, &old, "old"), Err(ErrorCode::StaleFence));
    assert_eq!(count(&service), 0);
    assert_eq!(upsert(&service, &new, "new"), Ok(()));

    let args = json!({ "scope": new.scope, "fence": new.fence });
    run(&service, "lease.release", args);
    assert_eq!(upsert(&service, &new, "late"), Err(ErrorCode::LeaseNotHeld));
    let next = acquire(&service, ROOT, "scan@2");
    assert_eq!(upsert(&service, &new, "late"), Err(ErrorCode::StaleFence));
    let guessed = Lease {
        fence: Fence::new(next.fence.value() + 1),
        ..next
    };
    assert_eq!(
        upsert(&service, &guessed, "x"),
        Err(ErrorCode::LeaseNotHeld)
    );
    assert_eq!(count(&service), 1);
}

/// D06: fences restarted at 1 with the process, so an old request could match again.
#[test]
fn a_fence_from_before_a_restart_never_matches() {
    let scratch = Scratch::new("restart");
    let before = {
        let service = service(&scratch);
        acquire(&service, ROOT, "scan@1")
    };
    let service = service(&scratch);
    assert_eq!(upsert(&service, &before, "a"), Err(ErrorCode::LeaseNotHeld));
    let after = acquire(&service, ROOT, "scan@1");
    assert_ne!(after.fence, before.fence);
    assert!(upsert(&service, &before, "a").is_err());
    assert_eq!(count(&service), 0);
}

/// D06: another module used to be able to push out a holder that was still writing.
#[test]
fn a_live_lease_is_not_taken_by_another_module_or_an_older_generation() {
    let scratch = Scratch::new("held");
    let service = service(&scratch);
    let args = json!({ "scope": Scope::library(ROOT).unwrap(), "ttl_ms": 60_000 });
    let request = CmdRequest::unfenced(args);
    let take = |module: &str, generation| {
        let caller = Caller::new(module, generation);
        let result = service.dispatch_as(Some(&caller), "lease.acquire", &request);
        result.map_err(|error| error.code)
    };
    take("scan", 2).unwrap();
    assert_eq!(take("metadata", 1).unwrap_err(), ErrorCode::LeaseHeld);
    assert_eq!(take("scan", 1).unwrap_err(), ErrorCode::LeaseHeld);
    assert_eq!(take("artwork", 1).unwrap_err(), ErrorCode::OwnerMismatch);
    take("scan", 3).unwrap();
}

#[test]
fn a_lease_command_needs_scope_and_fence_and_others_refuse_them() {
    let scratch = Scratch::new("envelope");
    let service = service(&scratch);
    let lease = acquire(&service, ROOT, "scan@1");
    let args = json!({ "items": [item("a")] });
    fails(
        &service,
        "scan.upsert_movies",
        args.clone(),
        ErrorCode::ScopeRequired,
    );
    let no_fence = CmdRequest {
        fence: None,
        ..lease.request(args)
    };
    let error = service
        .dispatch("scan.upsert_movies", &no_fence)
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::FenceRequired);
    let tag = lease.request(json!({ "movie_id": 1, "tag": "x" }));
    let error = service.dispatch("catalog.tags.add", &tag).unwrap_err();
    assert_eq!(error.code, ErrorCode::UnexpectedFence);
    for (name, args) in [
        ("admin.snapshot", json!({ "dest": "backups/a.db" })),
        ("admin.restore", json!({ "src": "backups/a.db" })),
        ("admin.migrate", json!({})),
    ] {
        let error = service.dispatch(name, &lease.request(args)).unwrap_err();
        assert_eq!(error.code, ErrorCode::UnexpectedFence, "{name}");
    }
    fails(
        &service,
        "does.not.exist",
        json!({}),
        ErrorCode::UnknownCommand,
    );
}

/// D07: a takeover between the fence check and the commit let the old holder's write in.
#[test]
fn a_lease_cannot_change_hands_while_its_command_is_writing() {
    let scratch = Scratch::new("race");
    let service = Arc::new(service(&scratch));
    let names: Vec<Json> = (0..900).map(|index| item(&format!("n{index}"))).collect();
    let names = Arc::new(names);
    // Its own connection: asking the service would wait for the transaction.
    let reader = rusqlite::Connection::open(scratch.join("browser.db")).unwrap();
    let stored = || {
        let found = support::query(&reader, "SELECT COUNT(*) FROM movies").unwrap();
        found[0][0].as_u64().unwrap() as usize
    };
    for round in 0..8 {
        let old = acquire(&service, ROOT, "scan@1");
        let barrier = Arc::new(Barrier::new(2));
        let writing = {
            let (service, barrier, names) = (service.clone(), barrier.clone(), names.clone());
            std::thread::spawn(move || {
                let request = old.request(json!({ "items": *names }));
                barrier.wait();
                service.dispatch("scan.upsert_movies", &request).is_ok()
            })
        };
        barrier.wait();
        std::thread::sleep(std::time::Duration::from_millis(round));
        acquire(&service, ROOT, "scan@1");
        let seen = stored();
        let finished = writing.join().unwrap();
        assert_eq!(seen, if finished { names.len() } else { 0 });
        assert_eq!(stored(), seen, "a write landed after the takeover");
        support::seed(&service, "DELETE FROM movies");
    }
}

#[test]
fn concurrent_writers_lose_nothing() {
    let scratch = Scratch::new("stress");
    let service = Arc::new(service(&scratch));
    const WRITERS: usize = 8;
    const EACH: usize = 40;
    let barrier = Arc::new(Barrier::new(WRITERS + 1));
    let writers: Vec<_> = (0..WRITERS)
        .map(|writer| {
            let (service, barrier) = (service.clone(), barrier.clone());
            std::thread::spawn(move || {
                let root = format!("/media/{writer}");
                let lease = acquire(&service, &root, "scan@1");
                barrier.wait();
                for index in 0..EACH {
                    let path = format!("{root}/{index}.mkv");
                    let item = json!({ "path": path, "media_root": root, "code": "c" });
                    let args = json!({ "items": [item] });
                    let id =
                        lease.run(&service, "scan.upsert_movies", args)["movie_ids"][0].clone();
                    let progress = json!({ "movie_id": id, "position": 95.0, "duration": 100.0 });
                    run(&service, "user_state.save_progress_with_watched", progress);
                    let tag = json!({ "movie_id": id, "tag": "favorite" });
                    run(&service, "catalog.tags.add", tag);
                }
            })
        })
        .collect();
    let path = scratch.join("browser.db");
    let reader = rusqlite::Connection::open(&path).unwrap();
    barrier.wait();
    while !writers.iter().all(std::thread::JoinHandle::is_finished) {
        // A reader never sees a watched movie without its tag, or the other way round.
        let torn = "SELECT item_id FROM user_data WHERE CAST(item_id AS INTEGER) NOT IN \
                    (SELECT movie_id FROM tags WHERE tag='watched')";
        assert_eq!(support::query(&reader, torn).unwrap(), Vec::<Json>::new());
    }
    for writer in writers {
        writer.join().unwrap();
    }
    assert_eq!(count(&service), WRITERS * EACH);
    assert_eq!(
        rows(&service, "SELECT id FROM tags").len(),
        2 * WRITERS * EACH
    );
    assert_eq!(
        rows(&service, "SELECT item_id FROM user_data WHERE played=1").len(),
        WRITERS * EACH
    );
    assert_eq!(rows(&service, "PRAGMA integrity_check"), [json!(["ok"])]);
}

#[test]
fn a_batch_within_one_chunk_is_all_or_nothing() {
    let scratch = Scratch::new("batch");
    let service = service(&scratch);
    let lease = acquire(&service, ROOT, "scan@1");
    let good = |index: usize| entry(&lease, json!({ "items": [item(&format!("b{index}"))] }));
    let mut entries: Vec<_> = (0..10).map(good).collect();
    entries.push(entry(&lease, json!({ "items": 42 })));
    let error = service.batch(&BatchRequest::new(entries)).unwrap_err();
    assert_eq!(
        (error.code, error.committed),
        (ErrorCode::InvalidArguments, Some(0))
    );
    assert_eq!(count(&service), 0);
    let entries = (0..10).map(good).collect();
    assert_eq!(
        service.batch(&BatchRequest::new(entries)).unwrap().len(),
        10
    );
    assert_eq!(count(&service), 10);
}

/// D16: the caller could not tell how much of a failed batch was already stored.
#[test]
fn a_failed_batch_reports_the_entries_that_were_committed() {
    let scratch = Scratch::new("chunks");
    let writer = Writer::open(scratch.join("browser.db"), scratch.path()).unwrap();
    let config = ServiceConfig {
        batch_chunk: 4,
        ..ServiceConfig::default()
    };
    let service = Service::new(writer, config).unwrap();
    let lease = acquire(&service, ROOT, "scan@1");
    let mut entries: Vec<_> = (0..10)
        .map(|index| entry(&lease, json!({ "items": [item(&format!("b{index}"))] })))
        .collect();
    entries[9].args = json!({ "items": 42 });
    let error = service.batch(&BatchRequest::new(entries)).unwrap_err();
    assert_eq!(error.committed, Some(8));
    assert_eq!(count(&service), 8);
}

#[test]
fn a_transaction_takes_two_hundred_entries_unless_configured() {
    let scratch = Scratch::new("default-chunk");
    let service = service(&scratch);
    let mut entries: Vec<_> = (0..401)
        .map(|index| BatchEntry {
            name: "catalog.categories.create".to_owned(),
            scope: None,
            fence: None,
            args: json!({ "name": format!("c{index}") }),
        })
        .collect();
    entries[400].args = json!({ "name": "" });
    let error = service
        .batch(&BatchRequest::new(entries.clone()))
        .unwrap_err();
    assert_eq!(error.committed, Some(400));
    entries[399].args = json!({ "name": "" });
    let error = service.batch(&BatchRequest::new(entries)).unwrap_err();
    assert_eq!(error.committed, Some(200));
    assert_eq!(rows(&service, "SELECT id FROM categories").len(), 600);
}

#[test]
fn a_batch_has_one_owner_and_only_live_fences() {
    let scratch = Scratch::new("mixed");
    let service = service(&scratch);
    let old = acquire(&service, ROOT, "scan@1");
    let lease = acquire(&service, ROOT, "scan@1");
    let good = || entry(&lease, json!({ "items": [item("a")] }));
    let tag = BatchEntry {
        name: "catalog.tags.add".to_owned(),
        scope: None,
        fence: None,
        args: json!({ "movie_id": 1, "tag": "x" }),
    };
    let stale = entry(&old, json!({ "items": [item("b")] }));
    for (second, code) in [
        (tag, ErrorCode::MixedOwnerBatch),
        (stale, ErrorCode::StaleFence),
    ] {
        let error = service
            .batch(&BatchRequest::new(vec![good(), second]))
            .unwrap_err();
        assert_eq!(error.code, code);
    }
    assert_eq!(count(&service), 0);
}

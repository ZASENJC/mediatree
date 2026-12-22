use super::*;
use serde_json::json;

fn store() -> (Arc<Mutex<RuntimeDb>>, Tasks) {
    let runtime = Arc::new(Mutex::new(RuntimeDb::open_in_memory().expect("runtime.db")));
    let tasks = Tasks::open(Arc::clone(&runtime)).expect("tasks");
    (runtime, tasks)
}

fn new(kind: &str, scope: &str) -> NewTask {
    NewTask {
        kind: kind.to_string(),
        scope: scope.to_string(),
        trigger: "manual".to_string(),
        payload: json!({ "root": scope }),
    }
}

fn patch(document: Value) -> TaskPatch {
    serde_json::from_value(document).expect("patch")
}

#[tokio::test]
async fn one_unfinished_task_per_kind_and_scope() {
    let (_, tasks) = store();
    let (first, created) = tasks.create("scan", 1, new("scan", "a")).expect("create");
    assert!(created);
    let (same, created) = tasks
        .create("catalog", 1, new("scan", "a"))
        .expect("create");
    assert!(!created);
    assert_eq!(same.id, first.id);
    assert!(
        tasks
            .create("scan", 1, new("scan", "b"))
            .expect("other scope")
            .1
    );

    tasks
        .patch("scan", 1, &first.id, patch(json!({ "state": "done" })))
        .expect("done");
    let (next, created) = tasks.create("scan", 1, new("scan", "a")).expect("again");
    assert!(created);
    let all = tasks.list(&TaskFilter::default()).expect("list");
    assert_eq!(all[0].id, next.id, "newest first");
    assert_eq!(all.len(), 3);
    let active = TaskFilter {
        active: true,
        ..TaskFilter::default()
    };
    assert_eq!(tasks.list(&active).expect("active").len(), 2);
}

#[tokio::test]
async fn only_the_owner_reports_and_only_until_the_end() {
    let (_, tasks) = store();
    let id = tasks.create("scan", 1, new("scan", "a")).expect("new").0.id;
    let running = || patch(json!({ "state": "running" }));
    assert!(matches!(
        tasks.patch("backup", 1, &id, running()),
        Err(TaskError::NotOwner)
    ));
    tasks.patch("scan", 1, &id, running()).expect("running");
    assert!(matches!(
        tasks.patch("scan", 1, &id, patch(json!({ "state": "queued" }))),
        Err(TaskError::BadTransition(..))
    ));

    let report = json!({ "progress": { "done": 1 }, "checkpoint": { "at": 5 } });
    let task = tasks.patch("scan", 1, &id, patch(report)).expect("report");
    assert_eq!(task.checkpoint, json!({ "at": 5 }));
    let cleared = json!({ "checkpoint": null });
    let task = tasks.patch("scan", 1, &id, patch(cleared)).expect("clear");
    assert_eq!(task.checkpoint, Value::Null);
    assert_eq!(
        task.progress,
        json!({ "done": 1 }),
        "absent means unchanged"
    );

    let failed = json!({ "state": "failed", "error": "磁盘已满" });
    let task = tasks.patch("scan", 1, &id, patch(failed)).expect("failed");
    assert!(task.finished_at.is_some());
    // The answer is the same while the task lingers in memory and afterwards.
    for _ in 0..2 {
        assert!(matches!(
            tasks.patch("scan", 1, &id, running()),
            Err(TaskError::Finished)
        ));
        tokio::time::sleep(Duration::from_millis(1100)).await;
    }
    assert_eq!(tasks.get(&id).expect("kept").error, json!("磁盘已满"));
    assert!(matches!(tasks.get("nope"), Err(TaskError::NotFound)));
}

#[tokio::test]
async fn cancelling_waits_for_the_owner_unless_nobody_runs_it() {
    let (_, tasks) = store();
    let id = tasks.create("scan", 1, new("scan", "a")).expect("new").0.id;
    assert_eq!(tasks.cancel(&id).expect("cancel").state, TaskState::Queued);
    let running = patch(json!({ "state": "running" }));
    let task = tasks.patch("scan", 1, &id, running).expect("start");
    assert_eq!(task.state, TaskState::Cancelling);
    assert!(task.cancel_requested);
    tasks.interrupt("scan", 1);
    let task = tasks.cancel(&id).expect("cancel");
    assert_eq!(task.state, TaskState::Cancelled);
    assert_eq!(tasks.cancel(&id).expect("again"), task);
}

#[tokio::test]
async fn a_lost_process_interrupts_its_own_generation_only() {
    let (_, tasks) = store();
    let running = || patch(json!({ "state": "running" }));
    let old = tasks.create("scan", 1, new("scan", "a")).expect("new").0.id;
    let taken_over = tasks.create("scan", 1, new("scan", "b")).expect("new").0.id;
    let other = tasks
        .create("backup", 1, new("backup", ""))
        .expect("new")
        .0
        .id;
    for id in [&old, &taken_over] {
        tasks.patch("scan", 1, id, running()).expect("running");
    }
    tasks
        .patch("scan", 2, &taken_over, running())
        .expect("resumed");
    tasks.interrupt("scan", 1);
    let state = |id: &str| tasks.get(id).expect("task").state;
    assert_eq!(state(&old), TaskState::Interrupted);
    assert_eq!(state(&taken_over), TaskState::Running);
    assert_eq!(state(&other), TaskState::Queued);
    tasks.patch("scan", 2, &old, running()).expect("resume");
    assert_eq!(state(&old), TaskState::Running);
}

#[tokio::test]
async fn a_host_restart_keeps_the_checkpoint_and_interrupts() {
    let (runtime, tasks) = store();
    let id = tasks.create("scan", 7, new("scan", "a")).expect("new").0.id;
    let report = json!({ "state": "running", "checkpoint": [1, 2] });
    tasks.patch("scan", 7, &id, patch(report)).expect("report");
    let tasks = Tasks::open(runtime).expect("reopen");
    let task = tasks.get(&id).expect("task");
    assert_eq!(task.state, TaskState::Interrupted);
    assert_eq!(task.checkpoint, json!([1, 2]));
    assert_eq!(task.payload, json!({ "root": "a" }));
}

#[tokio::test]
async fn progress_is_merged_to_one_write_and_one_message_per_second() {
    let (runtime, tasks) = store();
    let mut updates = tasks.subscribe();
    let id = tasks.create("scan", 1, new("scan", "a")).expect("new").0.id;
    assert_eq!(updates.recv().await.expect("created")["state"], "queued");
    for done in 1..=50 {
        let report = patch(json!({ "progress": { "done": done } }));
        tasks.patch("scan", 1, &id, report).expect("report");
    }
    let stored = || lock(&runtime).task(&id).expect("row").expect("present");
    assert_eq!(stored().progress, Value::Null, "not written yet");
    assert_eq!(
        tasks.get(&id).expect("task").progress,
        json!({ "done": 50 })
    );

    let merged = updates.recv().await.expect("merged");
    assert_eq!(merged["progress"], json!({ "done": 50 }));
    assert!(merged.get("payload").is_none() && merged.get("checkpoint").is_none());
    assert_eq!(stored().progress, json!({ "done": 50 }));
    assert!(updates.try_recv().is_err(), "nothing else was sent");
}

#[test]
fn old_finished_tasks_are_forgotten_beyond_the_newest() {
    let runtime = RuntimeDb::open_in_memory().expect("runtime.db");
    let task = |index: u32| Task {
        id: format!("{index:026}"),
        kind: "scan".to_string(),
        scope: index.to_string(),
        owner: "scan".to_string(),
        trigger: "manual".to_string(),
        state: TaskState::Done,
        cancel_requested: false,
        progress: Value::Null,
        checkpoint: Value::Null,
        payload: Value::Null,
        result: Value::Null,
        error: Value::Null,
        created_at: iso8601(0),
        updated_at: iso8601(0),
        finished_at: Some(iso8601(0)),
    };
    for index in 0..205 {
        runtime.save_task(&task(index)).expect("save");
    }
    assert_eq!(prune(&runtime).expect("prune"), 5);
    assert!(runtime.task(&task(4).id).expect("query").is_none());
    assert!(runtime.task(&task(5).id).expect("query").is_some());
}

#[tokio::test]
async fn a_restored_library_ends_scans_and_scrapes_for_good() {
    let (runtime, tasks) = store();
    let create = |owner, kind| tasks.create(owner, 1, new(kind, "a")).expect("new").0.id;
    let scan = create("scan", "scan");
    let scrape = create("metadata", "scrape");
    let restore = create("backup", "restore");
    let running = || patch(json!({ "state": "running", "checkpoint": { "movie": 7 } }));
    for (owner, id) in [("scan", &scan), ("metadata", &scrape), ("backup", &restore)] {
        tasks.patch(owner, 1, id, running()).expect("running");
    }
    tasks.interrupt("metadata", 1);

    tasks.library_replaced().expect("replaced");
    for (owner, id) in [("scan", &scan), ("metadata", &scrape)] {
        let task = tasks.get(id).expect("task");
        assert_eq!(task.state, TaskState::Failed);
        assert_eq!(task.error["code"], "database_restored");
        let late = tasks.patch(owner, 2, id, running());
        assert!(matches!(late, Err(TaskError::Finished)), "{late:?}");
    }
    assert_eq!(tasks.get(&restore).expect("task").state, TaskState::Running);
    let again = Tasks::open(runtime).expect("reopened");
    let state = again.get(&scan).expect("task").state;
    assert_eq!(state, TaskState::Failed);
    assert!(again.create("scan", 2, new("scan", "a")).expect("new").1);
}

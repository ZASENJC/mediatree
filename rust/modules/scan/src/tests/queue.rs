use crate::{ScanJob, ScanQueue};

fn job(media_root: &str, trigger: &str) -> Option<ScanJob> {
    Some(ScanJob {
        media_root: media_root.to_owned(),
        trigger: trigger.to_owned(),
    })
}

#[test]
fn changes_beyond_the_limit_wait_instead_of_being_lost() {
    let mut queue = ScanQueue::new(3);
    for root in ["a", "b", "c"] {
        assert_eq!(queue.request(root, "watcher"), job(root, "watcher"));
    }
    assert_eq!(queue.request("d", "watcher"), None);
    assert_eq!(queue.request("e", "manual"), None);
    assert_eq!(queue.request("d", "watcher"), None);
    assert_eq!(queue.finished("b"), job("d", "watcher"));
    assert_eq!(queue.finished("a"), job("e", "manual"));
    for root in ["c", "d", "e"] {
        assert_eq!(queue.finished(root), None);
    }
}

#[test]
fn requests_during_a_scan_become_one_follow_up() {
    let mut queue = ScanQueue::new(1);
    assert_eq!(queue.request("a", "manual"), job("a", "manual"));
    assert_eq!(queue.request("a", "watcher"), None);
    assert_eq!(queue.request("a", "watcher"), None);
    assert_eq!(queue.request("b", "watcher"), None);
    // Another library that already waits goes first.
    assert_eq!(queue.finished("a"), job("b", "watcher"));
    assert_eq!(queue.finished("b"), job("a", "queued"));
    assert_eq!(queue.finished("a"), None);
}

#[test]
fn cancelling_drops_what_has_not_started() {
    let mut queue = ScanQueue::new(1);
    assert_eq!(queue.request("a", "manual"), job("a", "manual"));
    queue.request("a", "watcher");
    queue.request("b", "watcher");
    queue.forget("a");
    queue.forget("b");
    assert_eq!(queue.finished("a"), None);
    assert_eq!(queue.request("b", "manual"), job("b", "manual"));
}

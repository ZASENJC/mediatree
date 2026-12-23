//! Processes this one is the parent of, by birth or because their own parent died.
//!
//! They are told apart by their relation to this process, never by name: other programs on
//! the machine run `ffmpeg` too.

use std::collections::BTreeSet;
use std::time::Duration;

use rustix::process::{
    getpid, kill_process, kill_process_group, set_child_subreaper, waitpid, Pid, Signal,
    WaitOptions,
};
use tokio::time::Instant;

const COLLECT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Child {
    pid: i32,
    group: i32,
    ended: bool,
}

/// Makes orphans below this process its children even when it is not PID 1.
pub(crate) fn adopt_orphans() {
    let _ = set_child_subreaper(Some(getpid()));
}

/// Collects exited orphans forever.
///
/// Processes started here are waited for elsewhere within milliseconds, so one that has
/// still not been collected an interval later belongs to nobody else.
pub(crate) async fn collect() {
    let mut before = BTreeSet::new();
    loop {
        tokio::time::sleep(COLLECT).await;
        let ended = children().into_iter().filter(|child| child.ended);
        let now: BTreeSet<i32> = ended.map(|child| child.pid).collect();
        for orphan in now.intersection(&before) {
            wait_for(*orphan);
        }
        before = now;
    }
}

/// Ends every child and what they leave behind, for a caller that has none of its own left.
pub(crate) async fn end_all(grace: Duration) {
    let started = Instant::now();
    let mut asked = BTreeSet::new();
    loop {
        let children = children();
        if children.is_empty() {
            return;
        }
        let overdue = started.elapsed() >= grace;
        for child in children {
            if child.ended {
                wait_for(child.pid);
            } else if overdue {
                child.signal(Signal::KILL);
            } else if asked.insert(child.pid) {
                child.signal(Signal::TERM);
            }
        }
        // Whoever cannot be killed is stuck in the kernel; waiting longer changes nothing.
        if started.elapsed() >= grace + Duration::from_secs(1) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

impl Child {
    /// Reaches its group too, unless that is this process's own.
    fn signal(&self, signal: Signal) {
        let own = rustix::process::getpgrp().as_raw_nonzero().get();
        let _ = match (Pid::from_raw(self.group), Pid::from_raw(self.pid)) {
            (Some(group), _) if self.group != own => kill_process_group(group, signal),
            (_, Some(pid)) => kill_process(pid, signal),
            _ => return,
        };
    }
}

fn wait_for(pid: i32) {
    if let Some(pid) = Pid::from_raw(pid) {
        let _ = waitpid(Some(pid), WaitOptions::NOHANG);
    }
}

fn children() -> Vec<Child> {
    let own = std::process::id().to_string();
    let processes = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    processes
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            // The command name may contain spaces and parentheses; the fields follow the
            // last one: state, parent, group.
            let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
            let ended = fields.next()? == "Z";
            (fields.next()? == own).then_some(())?;
            let group = fields.next()?.parse().ok()?;
            Some(Child { pid, group, ended })
        })
        .collect()
}

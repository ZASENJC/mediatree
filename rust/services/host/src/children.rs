//! Processes this one is the parent of, by birth or because their own parent died.
//!
//! They are told apart by their relation to this process, never by name: other programs on
//! the machine run `ffmpeg` too.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use rustix::process::{kill_process, kill_process_group, waitpid, Pid, Signal, WaitOptions};
use tokio::time::Instant;

const LOOK: Duration = Duration::from_secs(1);
/// After this many looks an orphan has had its time to end, and an exited process that has
/// still not been collected belongs to nobody else.
const LOOKS: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Child {
    pid: i32,
    group: i32,
    ended: bool,
    name: String,
}

/// Makes orphans below this process its children even when it is not PID 1.
pub(crate) fn adopt_orphans() {
    #[cfg(target_os = "linux")]
    let _ = rustix::process::set_child_subreaper(Some(rustix::process::getpid()));
}

/// Ends and collects orphans forever, and reports those it ends.
pub(crate) async fn tend(report: impl Fn(&str)) {
    let mut before = BTreeMap::new();
    loop {
        tokio::time::sleep(LOOK).await;
        let mut now = BTreeMap::new();
        for child in children() {
            if !child.ended && !is_orphan(child.pid) {
                continue;
            }
            let key = (child.pid, child.ended);
            let looks = before.get(&key).map_or(1, |looks| looks + 1);
            match (child.ended, looks) {
                (true, LOOKS..) => wait_for(child.pid),
                (false, 1) => {
                    // Not the command line: it names files of the library.
                    report(&format!("结束遗留的进程 {}（{}）", child.name, child.pid));
                    child.signal(Signal::TERM);
                }
                (false, LOOKS..) => child.signal(Signal::KILL),
                _ => {}
            }
            now.insert(key, looks);
        }
        before = now;
    }
}

/// Whether a module started this child and then died. What this process starts itself is
/// either a module, which has a token, or has no module's name; programs of a module have
/// its name but not its token, see `mt_proc::Spec`.
fn is_orphan(pid: i32) -> bool {
    let environment = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
    let has = |name: &[u8]| {
        let mut entries = environment.split(|byte| *byte == 0);
        entries.any(|entry| entry.starts_with(name))
    };
    has(b"MT_MODULE_ID=") && !has(b"MT_INTERNAL_TOKEN=")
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
            let (start, fields) = stat.rsplit_once(')')?;
            let mut fields = fields.split_whitespace();
            let ended = fields.next()? == "Z";
            (fields.next()? == own).then_some(())?;
            let group = fields.next()?.parse().ok()?;
            let name = start.split_once('(')?.1.to_string();
            Some(Child {
                pid,
                group,
                ended,
                name,
            })
        })
        .collect()
}

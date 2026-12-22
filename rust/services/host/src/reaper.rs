//! Orphan collection: as PID 1 the host inherits every process whose parent died.

use std::collections::BTreeSet;
use std::time::Duration;

use rustix::process::{getpid, set_child_subreaper, waitpid, Pid, WaitOptions};

const INTERVAL: Duration = Duration::from_secs(2);

/// Makes the host inherit orphans even when it is not PID 1, then collects them forever.
///
/// Processes the host started itself are waited for elsewhere within milliseconds, so a
/// zombie that is still there one interval later belongs to nobody else.
pub async fn run() {
    let _ = set_child_subreaper(Some(getpid()));
    let mut before = BTreeSet::new();
    loop {
        tokio::time::sleep(INTERVAL).await;
        let now = tokio::task::spawn_blocking(zombie_children)
            .await
            .unwrap_or_default();
        for orphan in now.intersection(&before) {
            let _ = waitpid(Pid::from_raw(*orphan), WaitOptions::NOHANG);
        }
        before = now;
    }
}

fn zombie_children() -> BTreeSet<i32> {
    let own = std::process::id();
    let mut zombies = BTreeSet::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|name| name.parse::<i32>().ok()) else {
            continue;
        };
        let stat = std::fs::read_to_string(entry.path().join("stat")).unwrap_or_default();
        // The command name may contain spaces and parentheses; the fields follow the last one.
        let mut fields = stat
            .rsplit_once(')')
            .map_or("", |(_, rest)| rest)
            .split_whitespace();
        if fields.next() == Some("Z") && fields.next().and_then(|p| p.parse().ok()) == Some(own) {
            zombies.insert(pid);
        }
    }
    zombies
}

//! One child process: its own group, stopped and collected as a whole.

use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use rustix::io::Errno;
use rustix::process::{kill_process_group, waitid, Pid, Signal, WaitId, WaitIdOptions};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::watch;
use tokio::time::Instant;

use super::output::{self, SharedLog};
use super::spec::SpawnPlan;
use crate::logs::ChildStream;

/// How often to look for an exit in case its signal was missed.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

/// How a process ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Exit {
    pub(super) code: Option<i32>,
    signal: Option<i32>,
}

impl std::fmt::Display for Exit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.code, self.signal) {
            (Some(code), _) => write!(formatter, "进程退出，状态码 {code}"),
            (None, Some(signal)) => write!(formatter, "进程被信号 {signal} 终止"),
            (None, None) => formatter.write_str("进程已不存在"),
        }
    }
}

/// A running process. Dropping it kills the group.
#[derive(Debug)]
pub(super) struct Process {
    pid: u32,
    stop: watch::Sender<Option<Duration>>,
    ended: watch::Receiver<Option<Exit>>,
}

impl Process {
    /// Starts `plan`, with its output going to `log` under the name `source`.
    pub(super) fn spawn(plan: &SpawnPlan, source: &str, log: SharedLog) -> std::io::Result<Self> {
        let mut command = Command::new(&plan.program);
        command
            .args(&plan.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        if let Some(cwd) = &plan.cwd {
            command.current_dir(cwd);
        }
        for name in &plan.env_remove {
            command.env_remove(name);
        }
        command.envs(plan.env.iter().map(|(name, value)| (name, value)));
        let mut child = command.spawn()?;
        let group = Group(Some(Pid::from_child(&child)));
        if let Some(pipe) = child.stdout.take() {
            output::forward(pipe.into(), source, ChildStream::Stdout, log.clone())?;
        }
        if let Some(pipe) = child.stderr.take() {
            output::forward(pipe.into(), source, ChildStream::Stderr, log)?;
        }
        let pid = child.id();
        let (stop, stopping) = watch::channel(None);
        let (ending, ended) = watch::channel(None);
        tokio::spawn(attend(child, group, stopping, ending));
        Ok(Self { pid, stop, ended })
    }

    pub(super) fn pid(&self) -> u32 {
        self.pid
    }

    /// Asks the group to end, and kills it after `grace`. Only the first call counts.
    pub(super) fn begin_stop(&self, grace: Duration) {
        self.stop.send_if_modified(|stop| {
            let first = stop.is_none();
            stop.get_or_insert(grace);
            first
        });
    }

    /// Stops the group and waits until it is collected.
    pub(super) async fn stop(self, grace: Duration) -> Exit {
        self.begin_stop(grace);
        self.ended().await
    }

    /// Completes when the group is gone.
    pub(super) fn ended(&self) -> impl std::future::Future<Output = Exit> + Send + 'static {
        let mut ended = self.ended.clone();
        async move {
            let exit = ended.wait_for(Option::is_some).await;
            exit.ok().and_then(|exit| *exit).unwrap_or_default()
        }
    }
}

/// The group of a leader that has not been collected yet, so that its number cannot belong
/// to anybody else. Killed when dropped.
struct Group(Option<Pid>);

impl Group {
    fn signal(&self, signal: Signal) {
        if let Some(leader) = self.0 {
            // Fails only when no member is left that could receive it.
            let _ = kill_process_group(leader, signal);
        }
    }

    /// Whether the leader has exited; it stays a zombie.
    fn leader_exited(&mut self) -> bool {
        let Some(leader) = self.0 else { return true };
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG;
        match waitid(WaitId::Pid(leader), options) {
            Ok(None) | Err(Errno::INTR) => false,
            Ok(Some(_)) => true,
            Err(_) => {
                // Somebody else collected it. The number is no longer ours to signal.
                self.0 = None;
                true
            }
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.signal(Signal::KILL);
    }
}

async fn attend(
    mut child: Child,
    mut group: Group,
    mut stopping: watch::Receiver<Option<Duration>>,
    ending: watch::Sender<Option<Exit>>,
) {
    let mut children = signal(SignalKind::child()).ok();
    let mut asked = false;
    let mut kill_at = None;
    while !group.leader_exited() {
        let child_changed = async {
            match &mut children {
                Some(children) => drop(children.recv().await),
                None => std::future::pending().await,
            }
        };
        let overdue = tokio::time::sleep_until(kill_at.unwrap_or_else(Instant::now));
        tokio::select! {
            () = child_changed => {}
            () = tokio::time::sleep(LOOK_AGAIN) => {}
            changed = stopping.changed(), if !asked => {
                asked = true;
                // Without anybody left to wait for it, the group ends at once.
                let grace = changed.ok().and_then(|()| *stopping.borrow()).unwrap_or_default();
                group.signal(Signal::TERM);
                kill_at = Some(Instant::now() + grace);
            }
            () = overdue, if kill_at.is_some() => {
                group.signal(Signal::KILL);
                kill_at = None;
            }
        }
    }
    // Members that outlived their leader go with it.
    group.signal(Signal::KILL);
    group.0 = None;
    let status = child.wait().ok();
    ending.send_replace(Some(Exit {
        code: status.and_then(|status| status.code()),
        signal: status.and_then(|status| status.signal()),
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(script: &str) -> Process {
        let plan = SpawnPlan {
            program: "/bin/sh".into(),
            args: vec!["-c".to_string(), script.to_string()],
            env: Vec::new(),
            env_remove: Vec::new(),
            cwd: None,
        };
        Process::spawn(&plan, "test@1", None).expect("spawn")
    }

    fn runs(pid: &str) -> bool {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"));
        stat.is_ok_and(|stat| !stat.contains(") Z "))
    }

    async fn read(path: &std::path::Path) -> String {
        for _ in 0..200 {
            match std::fs::read_to_string(path) {
                Ok(text) if text.ends_with('\n') => return text.trim().to_string(),
                _ => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
        panic!("{} was not written", path.display());
    }

    #[tokio::test]
    async fn an_exit_is_reported_with_its_reason() {
        let exit = shell("exit 3").ended().await;
        assert_eq!(exit.code, Some(3));
        let exit = shell("kill -9 $$").ended().await;
        assert_eq!(exit.to_string(), "进程被信号 9 终止");
    }

    #[tokio::test]
    async fn helpers_that_outlive_their_parent_are_ended_too() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("pid");
        let script = format!("sleep 300 & echo $! > {}; exit 0", file.display());
        shell(&script).ended().await;
        let helper = read(&file).await;
        for _ in 0..100 {
            if !runs(&helper) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the helper is still running");
    }

    #[tokio::test]
    async fn a_process_that_ignores_the_request_is_killed_after_the_grace() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("ready");
        let script = format!(
            "trap '' TERM; echo ok > {}; while :; do sleep 0.05; done",
            file.display()
        );
        let process = shell(&script);
        read(&file).await;
        let started = Instant::now();
        let exit = process.stop(Duration::from_millis(300)).await;
        assert_eq!(exit.signal, Some(9));
        assert!(started.elapsed() >= Duration::from_millis(300));
    }

    #[tokio::test]
    async fn dropping_the_handle_ends_the_process() {
        let process = shell("exec sleep 300");
        let ended = process.ended();
        drop(process);
        assert_eq!(ended.await.code, None);
    }
}

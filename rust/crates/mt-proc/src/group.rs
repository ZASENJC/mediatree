//! 进程组的启动、停止与回收。
//!
//! 组号就是组长的 pid。组长退出后先不回收（留作僵尸），组号便不会被系统分给别的进程，
//! 此时才能安全地清掉组里剩下的成员。

use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStderr, ChildStdout, Command, ExitStatus};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use rustix::io::Errno;
use rustix::process::{kill_process_group, waitid, Pid, Signal, WaitId, WaitIdOptions};
use tokio::sync::{oneshot, OwnedSemaphorePermit};

/// `SIGTERM` 之后多久改用 `SIGKILL`。验收要求客户端断开后 2 秒内没有残留进程，
/// 所以比 Python 的 2 秒略短。
pub const TERM_GRACE: Duration = Duration::from_millis(1500);

#[derive(Default)]
struct State {
    stopping: bool,
    reaped: bool,
}

struct Group {
    leader: Pid,
    /// 发信号与回收都在锁内进行，信号因此不会发给复用了同一组号的无关进程。
    state: Mutex<State>,
    ended: Condvar,
}

impl Group {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn signal(&self, state: &State, signal: Signal) {
        if !state.reaped {
            // 失败只可能是组里已经没有能收信号的进程。
            let _ = kill_process_group(self.leader, signal);
        }
    }

    fn kill_after_grace(&self) {
        let (state, _) = self
            .ended
            .wait_timeout_while(self.lock(), TERM_GRACE, |state| !state.reaped)
            .unwrap_or_else(PoisonError::into_inner);
        self.signal(&state, Signal::KILL);
    }

    /// 等组长退出，清掉同组残留，再回收组长。
    fn supervise(&self, child: &mut Child) -> io::Result<ExitStatus> {
        let exited = loop {
            let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
            match waitid(WaitId::Pid(self.leader), options) {
                Err(Errno::INTR) => {}
                other => break other,
            }
        };
        let mut state = self.lock();
        // 等待出错时组长可能还活着；先杀掉，下面的 `wait` 才不会一直阻塞。
        self.signal(&state, Signal::KILL);
        let status = child.wait();
        state.reaped = true;
        self.ended.notify_all();
        exited?;
        status
    }
}

/// 进程组的所有权：丢弃即停止整个组。
pub(crate) struct Guard(Arc<Group>);

impl Guard {
    /// 发 `SIGTERM` 并安排升级为 `SIGKILL`，不阻塞调用者。
    pub(crate) fn stop(&self) {
        let mut state = self.0.lock();
        if state.reaped || state.stopping {
            return;
        }
        state.stopping = true;
        self.0.signal(&state, Signal::TERM);
        let group = Arc::clone(&self.0);
        let escalation = thread::Builder::new()
            .name("mt-proc-stop".into())
            .spawn(move || group.kill_after_grace());
        if escalation.is_err() {
            self.0.signal(&state, Signal::KILL);
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(crate) struct Started {
    pub(crate) stdout: ChildStdout,
    pub(crate) stderr: ChildStderr,
    pub(crate) exit: oneshot::Receiver<io::Result<ExitStatus>>,
    pub(crate) guard: Guard,
}

/// 在独立进程组中启动 `command`。并发名额由监管线程持有，进程回收后才归还。
pub(crate) async fn start(
    mut command: Command,
    slot: Option<OwnedSemaphorePermit>,
) -> io::Result<Started> {
    let (started, starting) = oneshot::channel();
    // 由监管线程自己启动进程：线程建不出来就没有进程，不会留下无人回收的子进程。
    thread::Builder::new()
        .name("mt-proc".into())
        .spawn(move || {
            let mut child = match command.process_group(0).spawn() {
                Ok(child) => child,
                Err(error) => {
                    let _ = started.send(Err(error));
                    return;
                }
            };
            let group = Arc::new(Group {
                leader: Pid::from_child(&child),
                state: Mutex::default(),
                ended: Condvar::new(),
            });
            let (exited, exit) = oneshot::channel();
            if let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) {
                // 调用者已经放弃等待时，`Started` 在这里被丢弃，进程随即停止。
                let _ = started.send(Ok(Started {
                    stdout,
                    stderr,
                    exit,
                    guard: Guard(Arc::clone(&group)),
                }));
            }
            let status = group.supervise(&mut child);
            drop(slot);
            let _ = exited.send(status);
        })?;
    starting
        .await
        .map_err(|_| io::Error::other("the process supervisor stopped"))?
}

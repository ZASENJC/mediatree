//! What the container starts: runs the chosen application and starts it anew when it ends.
//!
//! An application package cannot replace this part, only a new image can. It therefore
//! knows nothing but how to choose a version, start it, and tell whether it works.

use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::{Duration, SystemTime};

use rustix::process::{kill_process_group, Pid, Signal};
use tokio::process::{Child, Command};
use tokio::time::Instant;

use crate::children;
use crate::logs::{say, LogLevel};
use crate::signals::Stopping;
use releases::{damaged_file, Choice, Progress, Releases, ATTEMPTS};

pub(crate) mod releases;

/// The argument that makes `mt-host` the application's supervisor instead of this.
pub const SUPERVISE: &str = "supervise";
/// The status of a supervisor that found its version unable to work.
pub const UNUSABLE: u8 = 3;

/// How long a version may go without either working or a sign of being busy.
pub(crate) const START_LIMIT: Duration = Duration::from_secs(5 * 60);
/// When the files of a version that has worked are compared with its manifest. Not at once,
/// because reading all of them would slow down the start.
const CHECK_AFTER: Duration = Duration::from_secs(30);
/// Somewhat more than the supervisor needs for its own shutdown, and less than the ten
/// seconds Docker waits.
const STOP_LIMIT: Duration = Duration::from_millis(9200);
/// For what a supervisor that broke off left running.
const LEFTOVERS: Duration = Duration::from_secs(3);
const PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_secs(30);
/// From this pause on, a version that used to work has failed several times in a row.
const HINT_AFTER: Duration = Duration::from_secs(8);
const HINT: &str = "应用包的文件完好，但程序反复退出，请先看上面的原因。\
                    要改用镜像自带的版本，删除数据目录里的 releases/current，再重启容器";

/// Where to look for applications.
#[derive(Debug, Clone)]
pub struct Places {
    /// The data directory.
    pub data_dir: PathBuf,
    /// The application of the image.
    pub base_dir: PathBuf,
}

enum Ending {
    /// Asked to stop, which it did.
    Stopped,
    /// Asked to be started again, perhaps in another version.
    Again,
    Failed {
        reason: String,
        status: u8,
    },
}

/// Runs until SIGTERM or SIGINT, or until the image's own application fails. Returns the
/// exit status.
///
/// # Errors
///
/// An operator-facing reason why nothing could be started.
pub async fn run(places: Places) -> Result<u8, String> {
    let mut stopping = Stopping::new()?;
    children::adopt_orphans();
    tokio::spawn(children::tend(|text| say(LogLevel::Warning, text)));
    let mut releases = Releases::new(&places.data_dir, &places.base_dir);
    let mut last_reason = String::new();
    let mut pause = PAUSE;
    loop {
        if let Some(package) = releases.exhausted() {
            let reason = format!("{ATTEMPTS} 次都没有启动成功。{last_reason}");
            give_up(&mut releases, &package, reason.trim());
        }
        if let Some((package, file)) = releases.unreadable() {
            give_up(&mut releases, &package, &damaged(file));
        }
        let choice = releases.choose();
        let trial = begin_trial(&mut releases, &choice);
        let started = Instant::now();
        let patience = trial.map(|(package, _)| Patience::new(&releases, package));
        let ending = attend(&places, &choice, patience, &mut stopping).await;
        let still_on_trial = trial.filter(|(name, _)| releases.progress(name) != Progress::Works);
        match ending {
            Ending::Stopped | Ending::Again => {
                // Being asked to end says nothing about the version.
                if let Some((package, earlier)) = still_on_trial {
                    releases.record(package, Progress::Attempts(earlier));
                }
                if matches!(ending, Ending::Stopped) {
                    return Ok(0);
                }
                pause = PAUSE;
            }
            Ending::Failed { reason, status } => {
                say(LogLevel::Error, &reason);
                if let Some((package, earlier)) = still_on_trial {
                    releases.record(package, Progress::Attempts(earlier + 1));
                }
                pause = if still_on_trial.is_some() || started.elapsed() > LONGEST_PAUSE {
                    PAUSE
                } else {
                    LONGEST_PAUSE.min(pause * 2)
                };
                match (&choice.package, still_on_trial) {
                    (None, _) => return Ok(status),
                    (_, Some((package, _))) if status == UNUSABLE => {
                        give_up(&mut releases, package, &reason);
                    }
                    (Some(package), None) => {
                        // It has worked. Only its files can have become worse.
                        if let Some(file) = look_for_damage(&choice.dir).await {
                            give_up(&mut releases, package, &damaged(&file));
                            pause = PAUSE;
                        } else if pause >= HINT_AFTER {
                            say(LogLevel::Error, HINT);
                        }
                    }
                    _ => {}
                }
                last_reason = reason;
            }
        }
        tokio::select! {
            () = stopping.requested() => return Ok(0),
            () = tokio::time::sleep(pause) => {}
        }
    }
}

/// Counts the start that follows when the version has yet to prove itself. Returns its name
/// and the number of starts before.
fn begin_trial<'a>(releases: &mut Releases, choice: &'a Choice) -> Option<(&'a str, u32)> {
    let package = choice.package.as_deref()?;
    let Progress::Attempts(earlier) = releases.progress(package) else {
        return None;
    };
    releases.begin(package, earlier + 1);
    Some((package, earlier))
}

/// Not a task of the runtime, which would wait for it when the container is stopped.
async fn look_for_damage(dir: &Path) -> Option<String> {
    let (tell, told) = tokio::sync::oneshot::channel();
    let dir = dir.to_path_buf();
    std::thread::spawn(move || tell.send(damaged_file(&dir)));
    told.await.ok().flatten()
}

/// The updater recognises the beginning.
fn damaged(file: &str) -> String {
    format!("程序文件已损坏：{file}")
}

fn give_up(releases: &mut Releases, package: &str, reason: &str) {
    say(
        LogLevel::Error,
        &format!("版本 {package} 不能用，退回上一个版本"),
    );
    releases.give_up(package, reason);
}

/// Starts the application and stays with it to its end. `patience` is given while its
/// version has yet to prove itself.
async fn attend(
    places: &Places,
    choice: &Choice,
    mut patience: Option<Patience<'_>>,
    stopping: &mut Stopping,
) -> Ending {
    let program = choice.dir.join("bin/mt-host");
    let source = if choice.package.is_some() {
        "app-package"
    } else {
        "base"
    };
    say(
        LogLevel::Info,
        &format!("启动 {source}：{}", choice.dir.display()),
    );
    let mut command = std::process::Command::new(&program);
    command
        .arg(SUPERVISE)
        .env("MEDIATREE_APP_DIR", &choice.dir)
        .env("MEDIATREE_APP_SOURCE", source)
        .env("MEDIATREE_BASE_DIR", &places.base_dir)
        // A terminal's interrupt arrives here and is passed on once.
        .process_group(0);
    let mut child = match Command::from(command).spawn() {
        Ok(child) => child,
        Err(error) => {
            return Ending::Failed {
                reason: format!("无法启动 {}：{error}", program.display()),
                status: UNUSABLE,
            }
        }
    };
    let mut look = tokio::time::interval(Duration::from_secs(1));
    let has_worked = choice.package.is_some() && patience.is_none();
    let damage = async {
        tokio::time::sleep(CHECK_AFTER).await;
        look_for_damage(&choice.dir).await
    };
    tokio::pin!(damage);
    let mut is_checked = !has_worked;
    let ending = loop {
        tokio::select! {
            status = child.wait() => break ended(status),
            () = stopping.requested() => {
                end(&mut child).await;
                children::end_all(Duration::ZERO).await;
                return Ending::Stopped;
            }
            found = &mut damage, if !is_checked => {
                is_checked = true;
                if found.is_some() {
                    end(&mut child).await;
                    // Which file it is gets said when the version is given up.
                    break Ending::Failed {
                        reason: "程序文件与安装时不同".to_string(),
                        status: UNUSABLE,
                    };
                }
            }
            _ = look.tick(), if patience.is_some() => {
                match patience.as_mut().map(|patience| patience.look(Instant::now())) {
                    Some(Verdict::Wait) | None => {}
                    Some(Verdict::Works) => patience = None,
                    Some(Verdict::TooLong) => {
                        end(&mut child).await;
                        break Ending::Failed {
                            reason: format!("{} 分钟内没有启动成功", START_LIMIT.as_secs() / 60),
                            status: UNUSABLE,
                        };
                    }
                }
            }
        }
    };
    children::end_all(LEFTOVERS).await;
    ending
}

fn ended(status: std::io::Result<ExitStatus>) -> Ending {
    let reason = match &status {
        Ok(status) if status.success() => return Ending::Again,
        Ok(status) => match (status.code(), status.signal()) {
            (Some(code), _) if code == i32::from(UNUSABLE) => "程序无法工作".to_string(),
            (Some(code), _) => format!("程序异常退出，状态码 {code}"),
            (None, signal) => format!("程序被信号 {} 终止", signal.unwrap_or_default()),
        },
        Err(error) => format!("无法等待程序结束：{error}"),
    };
    let code = status.ok().and_then(|status| status.code());
    let status = code.and_then(|code| u8::try_from(code).ok()).unwrap_or(1);
    Ending::Failed { reason, status }
}

/// Asks the supervisor to stop, and kills it when it takes too long.
async fn end(child: &mut Child) {
    let group = child.id().and_then(|id| i32::try_from(id).ok());
    let signal = |signal| {
        if let Some(group) = group.and_then(Pid::from_raw) {
            let _ = kill_process_group(group, signal);
        }
    };
    signal(Signal::TERM);
    if tokio::time::timeout(STOP_LIMIT, child.wait())
        .await
        .is_err()
    {
        signal(Signal::KILL);
        let _ = child.wait().await;
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Wait,
    Works,
    TooLong,
}

/// Waits for a version to prove itself, for as long as it shows signs of being busy.
struct Patience<'a> {
    releases: &'a Releases,
    package: &'a str,
    sign: Option<SystemTime>,
    since: Instant,
}

impl<'a> Patience<'a> {
    fn new(releases: &'a Releases, package: &'a str) -> Self {
        Self {
            releases,
            package,
            sign: releases.last_sign(),
            since: Instant::now(),
        }
    }

    fn look(&mut self, now: Instant) -> Verdict {
        if self.releases.progress(self.package) == Progress::Works {
            return Verdict::Works;
        }
        let sign = self.releases.last_sign();
        if sign != self.sign {
            self.sign = sign;
            self.since = now;
        }
        if now.saturating_duration_since(self.since) < START_LIMIT {
            return Verdict::Wait;
        }
        // On a full disk a version cannot say that it works.
        if self.releases.is_writable() {
            Verdict::TooLong
        } else {
            self.since = now;
            Verdict::Wait
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_is_given_time_while_it_shows_signs_of_being_busy() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("releases")).expect("mkdir");
        let mut releases = Releases::new(dir.path(), dir.path());
        releases.record("1.2.00", Progress::Attempts(1));
        let watched = releases.clone();
        let mut patience = Patience::new(&watched, "1.2.00");
        let second = Duration::from_secs(1);
        let start = Instant::now();
        let busy = start + START_LIMIT - second;
        assert_eq!(patience.look(busy), Verdict::Wait);

        let later = SystemTime::now() + 60 * second;
        std::fs::File::open(dir.path().join("releases/starting"))
            .and_then(|record| record.set_modified(later))
            .expect("touch");
        assert_eq!(patience.look(busy), Verdict::Wait);
        assert_eq!(patience.look(busy + START_LIMIT - second), Verdict::Wait);
        assert_eq!(patience.look(busy + START_LIMIT), Verdict::TooLong);

        releases.record("1.2.00", Progress::Works);
        assert_eq!(patience.look(busy + START_LIMIT), Verdict::Works);
    }
}

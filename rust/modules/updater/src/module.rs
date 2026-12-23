use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mt_net::Transport;
use mt_proc::Spec;
use sdk::{InternalClient, Module, ModuleManifest, ModuleRoutes, Platform, Routes};
use serde_json::json;
use tokio::sync::Mutex;

use crate::docker::{Docker, Outcome};
use crate::handlers;
use crate::packages::Packages;
use crate::remote::Remote;
use crate::status::{Board, Change, Status, APP_PACKAGE, DOCKER_IMAGE};
use crate::version::{Installed, Locations, Weight};

const RESTART_ATTEMPTS: u32 = 5;
/// 助手容器换完容器的时间上限。换成功时本进程早已结束。
const REPLACED_WITHIN: Duration = Duration::from_secs(10 * 60);
/// host 退回文件损坏的版本时，原因以它开头。
const DAMAGED: &str = "程序文件已损坏";
/// `mt-host ready` 自己最多等 5 秒，机器慢时留有余量。
const READY_ANSWER: Duration = Duration::from_secs(20);
/// 问这么多次还有没启动好的，就不再等，正常间隔下约 5 分钟。
const READY_ROUNDS: u32 = 150;
const DONE: &str = "更新已完成。";
const WATCHING: &str =
    "新版本已经启动，正在确认网页和各个模块都正常，可能要几分钟。如果有问题，会自动换回旧版本。确认完成之前，请不要执行 docker compose up。";

/// 模块之外的东西，测试时换成替身。
#[derive(Debug, Clone)]
pub struct Environment {
    pub data: PathBuf,
    pub locations: Locations,
    /// 发布签名的公钥目录。
    pub keys: PathBuf,
    pub transport: Arc<dyn Transport>,
    pub docker: String,
    pub docker_socket: PathBuf,
    /// 接受重启请求的 host。
    pub host: Option<InternalClient>,
    /// 重试的基本间隔。
    pub pause: Duration,
    /// 重启前留给响应发回浏览器的时间。
    pub before_restart: Duration,
}

impl Environment {
    fn from_env(platform: &Platform) -> Result<Self, String> {
        let directory = |name: &str| std::env::var_os(name).filter(|it| !it.is_empty());
        let base = directory("MEDIATREE_BASE_DIR")
            .map_or_else(|| PathBuf::from("/opt/mediatree/base"), PathBuf::from);
        let context = platform.context();
        Ok(Self {
            data: context.data_dir.clone().ok_or("MT_DATA_DIR is not set")?,
            keys: base.with_file_name("keys"),
            locations: Locations {
                app: directory("MEDIATREE_APP_DIR").map_or_else(|| base.clone(), PathBuf::from),
                version_file: directory("MT_VERSION_FILE").map(PathBuf::from),
                source: std::env::var("MEDIATREE_APP_SOURCE").ok(),
                base,
            },
            transport: mt_net::transport_from_env().map_err(|error| error.to_string())?,
            docker: "docker".to_owned(),
            docker_socket: PathBuf::from("/var/run/docker.sock"),
            host: InternalClient::from_context(context),
            pause: Duration::from_secs(2),
            before_restart: Duration::from_secs(1),
        })
    }
}

#[derive(Debug)]
pub struct Updater {
    manifest: ModuleManifest,
    pub(crate) environment: Environment,
    pub(crate) remote: Remote,
    pub(crate) board: Board,
    pub(crate) docker: Docker,
    /// 更新与回滚同一时间只做一个。
    pub(crate) busy: Arc<Mutex<()>>,
}

impl Updater {
    pub fn from_env(platform: Platform) -> Result<Self, String> {
        Self::new(Environment::from_env(&platform)?)
    }

    pub fn new(environment: Environment) -> Result<Self, String> {
        let manifest = ModuleManifest::from_json(include_str!("../module.json"))
            .map_err(|error| error.to_string())?;
        let transport = Arc::clone(&environment.transport);
        let packages = Packages::new(&environment.data, environment.locations.base.clone());
        let installed = environment.locations.installed(&packages.releases);
        Ok(Self {
            manifest,
            remote: Remote::new(transport).map_err(|error| error.to_string())?,
            board: Board {
                packages,
                running: installed.effective().to_owned(),
            },
            docker: Docker {
                program: environment.docker.clone(),
                socket: environment.docker_socket.clone(),
                processes: mt_proc::Pool::new(1),
                data: environment.data.clone(),
            },
            busy: Arc::default(),
            environment,
        })
    }

    pub(crate) fn packages(&self) -> &Packages {
        &self.board.packages
    }

    pub(crate) fn keys(&self) -> &Path {
        &self.environment.keys
    }

    pub(crate) fn installed(&self) -> Installed {
        self.environment
            .locations
            .installed(&self.packages().releases)
    }

    /// 先让响应发出去，再请 host 重启整个服务。
    pub(crate) fn restart_soon(self: &Arc<Self>, version: &str, message: &str) {
        self.board.write(Change {
            status: "restarting",
            version,
            message,
            update_type: APP_PACKAGE,
            ..Change::default()
        });
        let (module, version) = (Arc::clone(self), version.to_owned());
        tokio::spawn(async move {
            tokio::time::sleep(module.environment.before_restart).await;
            if module.request_restart().await {
                return;
            }
            module.board.write(Change {
                status: "error",
                version: &version,
                message: "新版本已经装好，但服务没能自动重启。请手动重启容器完成切换。",
                update_type: APP_PACKAGE,
                ..Change::default()
            });
        });
    }

    /// 过了时限本进程还在，说明容器没有换成。不处理的话界面会一直停在“正在重启”。
    pub(crate) fn expect_replacement(self: &Arc<Self>) {
        let module = Arc::clone(self);
        tokio::spawn(async move {
            let started = module.board.read();
            tokio::time::sleep(REPLACED_WITHIN).await;
            let unchanged = |status: &Status| Some(status) == started.as_ref();
            if let Some(status) = module.board.read().filter(unchanged) {
                module.finish(&status, "error", &status.version, "完整镜像更新没有完成，当前版本仍在运行。详情见 data/updates/docker-update.log。");
            }
        });
    }

    async fn request_restart(&self) -> bool {
        let Some(host) = &self.environment.host else {
            return false;
        };
        for attempt in 1..=RESTART_ATTEMPTS {
            let body = json!({ "reason": "update" });
            match host.post_json("/internal/restart", Some(body)).await {
                Ok(_) => return true,
                Err(error) => tracing::warn!(%error, attempt, "the host did not accept a restart"),
            }
            tokio::time::sleep(self.environment.pause * attempt).await;
        }
        false
    }

    /// 核对上一个进程没做完的更新。
    fn settle(self: &Arc<Self>) {
        let status = self.board.read().unwrap_or_default();
        let by_image = status.update_type == DOCKER_IMAGE;
        let running = self.installed().runtime;
        let reason = match Outcome::read(&self.packages().updates) {
            // 换回来之前，新容器可能已经报告过成功。
            Some(Outcome::RolledBack(reason)) => Some(reason),
            // 用户已经照说明重建了容器。
            Some(Outcome::Stuck(_)) if running != status.version => Some(String::new()),
            _ => None,
        };
        if let Some(reason) = reason {
            if by_image {
                self.report_old_container(&status, &reason);
            }
            return Outcome::forget(&self.packages().updates);
        }
        match status.status.as_str() {
            "error" if by_image && Outcome::is_stuck(&self.packages().updates) => {
                self.look_again(status);
            }
            // 应用包更新的“校验中”是下载之后的一步，这里是新容器在等助手容器确认。
            "restarting" | "verifying" if by_image => self.confirm(&status),
            // 要用户做的事已经说过了，重建容器之后就不对了。
            "success" if by_image && status.message != DONE => {
                self.finish(&status, "success", &status.version, DONE);
            }
            "downloading" | "verifying" | "installing" => {
                self.packages().discard_staging();
                self.finish(
                    &status,
                    "error",
                    &status.version,
                    "更新在完成前中断，当前版本未受影响，请重新更新。",
                );
            }
            _ => match self.packages().taken_back(&running) {
                Some((failed, reason)) => self.report_fallback(&status, &failed, &reason),
                None if status.status == "restarting" => self.confirm(&status),
                None => {}
            },
        }
    }

    /// 更新中断后运行的仍是旧容器时，清理没有用上的新容器。
    fn clean_up(self: &Arc<Self>) {
        let status = self.board.read().unwrap_or_default();
        let is_unfinished = status.update_type == DOCKER_IMAGE && status.status != "success";
        // 已经占用时，本进程就在新容器里，正等着确认。
        let turn = Arc::clone(&self.busy).try_lock_owned();
        if let (true, Ok(turn)) = (is_unfinished, turn) {
            let docker = self.docker.clone();
            tokio::spawn(async move {
                let _turn = turn;
                docker.discard_leftover().await;
            });
        }
    }

    /// host 退回的可能是刚装的版本，也可能是早就装好、文件后来坏了的版本。
    fn report_fallback(&self, status: &Status, failed: &str, reason: &str) {
        if status.status == "error" && status.version == failed {
            return;
        }
        let running = self.installed().runtime;
        let reason = reason.trim_end_matches('。');
        let message = if reason.starts_with(DAMAGED) {
            format!("版本 {failed} 的{reason}。已改用 {running}，可以重新安装 {failed}。")
        } else {
            let reason = match reason {
                "" => String::new(),
                reason => format!("原因：{reason}。"),
            };
            format!("新版本 {failed} 启动失败，已自动退回 {running}。{reason}可以稍后重试，或等待下一个版本。")
        };
        self.board.write(Change {
            status: "error",
            version: failed,
            message: &message,
            update_type: APP_PACKAGE,
            logs: Some(Vec::new()),
            ..Change::default()
        });
    }

    /// 重启后先确认运行的确实是目标版本，再报告成功并清理旧包。
    fn confirm(self: &Arc<Self>, status: &Status) {
        let installed = self.installed();
        let by_image = status.update_type == DOCKER_IMAGE;
        let (running, replaced) = if by_image {
            (installed.effective(), &installed.base)
        } else {
            (installed.runtime.as_str(), &installed.runtime)
        };
        let (landed, target) = (Weight::of(replaced), Weight::of(&status.version));
        if landed != target && !landed.is_unknown() && !target.is_unknown() {
            tracing::warn!(
                running,
                target = status.version,
                "the update did not take effect"
            );
            if by_image {
                return self.report_old_container(status, "");
            }
            let message = format!("没有切换到 {0}，重启后运行的是 {running}。可以重新安装 {0}；如果还是这样，请使用完整镜像更新。", status.version);
            return self.finish(status, "error", &status.version, &message);
        }
        let outcome = Outcome::read(&self.packages().updates).filter(|_| by_image);
        let pause = self.environment.pause;
        if outcome == Some(Outcome::Watching) {
            self.finish(status, "verifying", running, WATCHING);
            let updates = self.packages().updates.clone();
            let module = Arc::clone(self);
            let outcome = async move {
                match Outcome::wait(&updates, pause).await {
                    Some(outcome) => outcome,
                    None => module.judge_alone().await,
                }
            };
            return self.report_later(status, running, outcome);
        }
        if !by_image && installed.overlay_active() && self.packages().is_on_trial(running) {
            let message = format!("已切换到 {running}，正在确认它能正常工作，大约需要一分钟。如果有问题，会自动换回原来的版本。");
            // 不用“校验中”：进程这时重启的话，它表示下载没有做完。
            self.finish(status, "restarting", running, &message);
            let (packages, version) = (self.packages().clone(), running.to_owned());
            // 不能工作的话，host 会结束本进程，由退回后的版本报告。
            let outcome = async move {
                while packages.is_on_trial(&version) {
                    tokio::time::sleep(pause).await;
                }
                Outcome::Done(String::new())
            };
            return self.report_later(status, running, outcome);
        }
        self.report(status, running, outcome);
    }

    /// 助手容器因为断电没有做完，只能自己看新版本是否正常。
    async fn judge_alone(&self) -> Outcome {
        let reason = match self.trouble().await {
            Some(reason) if !reason.is_empty() => reason,
            _ => return Outcome::Done(String::new()),
        };
        let updates = &self.packages().updates;
        Outcome::give_up(updates);
        let advice = match Outcome::recovery(updates) {
            Some(command) => format!("要换回旧版本，请在宿主机执行：{command}"),
            None => "详情见 data/updates/docker-update.log。".to_owned(),
        };
        Outcome::Unconfirmed(format!("{}。{advice}", reason.trim_end_matches('。')))
    }

    /// 上次说过新版本不正常。重启之后好了的话，不能再叫用户换回旧版本。
    fn look_again(self: &Arc<Self>, status: Status) {
        let module = Arc::clone(self);
        tokio::spawn(async move {
            let works = module
                .trouble()
                .await
                .is_some_and(|reason| reason.is_empty());
            if works && module.board.read().as_ref() == Some(&status) {
                Outcome::forget(&module.packages().updates);
                module.finish(&status, "success", &status.version, DONE);
            }
        });
    }

    /// 问 host 哪些部分不能用，全部正常时是空的，问不出来时为 `None`。还在启动的会等。
    async fn trouble(&self) -> Option<String> {
        let program = self.environment.locations.app.join("bin/mt-host");
        let mut rounds = 0;
        loop {
            let spec = Spec::new(program.display().to_string(), ["ready"])
                .with_timeout(Some(READY_ANSWER));
            let answer = self.docker.processes.run(spec).await.ok()?;
            let output = String::from_utf8_lossy(&answer.stdout);
            let reason = output.lines().nth(1).unwrap_or_default().to_owned();
            // 退出码见 host 的 `src/ready.rs`。
            match answer.code {
                Some(0) => return Some(String::new()),
                Some(3) if rounds < READY_ROUNDS => rounds += 1,
                Some(3 | 4) => return Some(reason),
                // 正在撤销没有完成的恢复。
                Some(5) => rounds = 0,
                _ => return None,
            }
            tokio::time::sleep(self.environment.pause).await;
        }
    }

    fn report_old_container(&self, status: &Status, reason: &str) {
        let installed = self.installed();
        let reason = match reason {
            "" => String::new(),
            reason => format!("原因：{}。", reason.trim_end_matches('。')),
        };
        let message = format!("完整镜像更新未生效，服务仍运行 {}。容器已回滚到旧版本，{reason}详情见 data/updates/docker-update.log。", installed.effective());
        self.finish(status, "error", &status.version, &message);
    }

    /// 确认新版本可用之前，不报告成功，也不开始别的更新。
    fn report_later(
        self: &Arc<Self>,
        status: &Status,
        running: &str,
        outcome: impl Future<Output = Outcome> + Send + 'static,
    ) {
        let turn = Arc::clone(&self.busy).try_lock_owned();
        let (module, status, running) = (Arc::clone(self), status.clone(), running.to_owned());
        tokio::spawn(async move {
            let _turn = turn;
            module.report(&status, &running, Some(outcome.await));
        });
    }

    fn report(&self, status: &Status, running: &str, outcome: Option<Outcome>) {
        let (result, message) = match outcome {
            None => ("success", DONE.to_owned()),
            Some(Outcome::Done(note)) => ("success", format!("{DONE}{note}")),
            Some(Outcome::Stuck(advice)) => (
                "error",
                format!("新版本不能正常工作，旧容器也已经不在了，没法自动换回。{advice}"),
            ),
            Some(Outcome::Unconfirmed(advice)) => (
                "error",
                format!("更新过程被打断，没能自动换回旧版本。新版本不正常：{advice}"),
            ),
            // 换回旧容器时本进程马上会被停止，由旧容器报告。
            Some(Outcome::RolledBack(_) | Outcome::Watching) => return,
        };
        self.finish(status, result, running, &message);
        if status.update_type == APP_PACKAGE {
            let removed = self.packages().clean(running);
            tracing::info!(?removed, "cleaned old app packages");
        }
    }

    fn finish(&self, before: &Status, status: &str, version: &str, message: &str) {
        self.board.write(Change {
            status,
            version,
            message,
            update_type: &before.update_type,
            ..Change::default()
        });
    }

    /// 当前状态。失败的版本后来已经装上时，改报成功；装好的版本不再运行时，不再提它。
    pub(crate) fn status(&self) -> Status {
        let Some(status) = self.board.read() else {
            return self.board.write(Change {
                status: "idle",
                ..Change::default()
            });
        };
        let current = self.board.running.as_str();
        let (running, done) = (Weight::of(current), Weight::of(&status.version));
        let is_known = !running.is_unknown() && !done.is_unknown();
        if status.status == "success" && is_known && running != done {
            return self.board.write(Change {
                status: "idle",
                ..Change::default()
            });
        }
        let unchanged = status.still_running.as_deref() == Some(current);
        let caught_up = !unchanged && Weight::of(current) >= Weight::of(&status.version);
        if status.status == "error" && !status.version.is_empty() && caught_up {
            return self.board.write(Change {
                status: "success",
                version: current,
                message: DONE,
                update_type: &status.update_type,
                logs: Some(Vec::new()),
                ..Change::default()
            });
        }
        status
    }
}

impl Module for Updater {
    fn manifest(&self) -> &ModuleManifest {
        &self.manifest
    }

    fn routes(self: Arc<Self>) -> ModuleRoutes {
        Routes::new(&self.manifest, Arc::clone(&self))
            .add("updater.check", handlers::check)
            .add("updater.perform", handlers::perform)
            .add("updater.status", handlers::status)
            .add("updater.rollback", handlers::rollback)
            .add("updater.changelog", handlers::changelog)
            .finish()
    }

    fn start(self: Arc<Self>) {
        self.settle();
        self.clean_up();
    }
}

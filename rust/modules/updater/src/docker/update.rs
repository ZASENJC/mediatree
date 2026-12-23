//! 拉取镜像，然后由助手容器替换当前容器。
//!
//! 当前容器停止时本进程也随之结束，所以替换由另一个容器执行，结果由重启后的新进程核对。

use std::path::{Path, PathBuf};
use std::time::Duration;

use mt_proc::{Pool, ProcError, Running, Spec};
use tokio::io::{AsyncBufReadExt as _, BufReader};

use super::{compose, image, run_command, swap, Container, LOG_MOUNT};
use crate::redact;
use crate::refusal::Refusal;
use crate::status::{Board, Change, DOCKER_IMAGE};

const HELPER_IMAGE: &str = "docker:cli";
const PULL: Duration = Duration::from_secs(300);
const PULL_HELPER: Duration = Duration::from_secs(120);
const SHORT: Duration = Duration::from_secs(10);
/// `docker run -d` 返回前的等待。
const LAUNCH: Duration = Duration::from_secs(60);
const TIMED_OUT: &str = "操作超时（5分钟），请检查网络连接";

/// 本机的 Docker。
#[derive(Debug, Clone)]
pub struct Docker {
    pub program: String,
    pub socket: PathBuf,
    pub processes: Pool,
    /// 数据目录在本容器里的位置。
    pub data: PathBuf,
}

/// 正在进行的一次更新，进度写进状态文件。
struct Progress<'a> {
    board: &'a Board,
    version: &'a str,
    logs: Vec<String>,
}

impl Progress<'_> {
    fn write(&self, status: &str, message: &str) {
        self.board.write(Change {
            status,
            version: self.version,
            message,
            update_type: DOCKER_IMAGE,
            logs: Some(redact::log_tail(&self.logs)),
            ..Change::default()
        });
    }

    /// 最后几行日志，用作错误说明。
    fn last_lines(&self) -> String {
        let logs = redact::log_tail(&self.logs);
        let last = logs[logs.len().saturating_sub(8)..].join("\n");
        last.chars().take(500).collect()
    }
}

impl Docker {
    /// 返回时助手容器已经在运行，本容器随后会被停止。
    pub async fn update(&self, board: &Board, version: &str) -> Result<(), Refusal> {
        let mut progress = Progress {
            board,
            version,
            logs: Vec::new(),
        };
        progress.write("installing", "正在准备完整镜像更新...");
        let result = self.replace(&mut progress).await;
        if let Err(refusal) = &result {
            if progress.logs.is_empty() {
                progress.logs.push(refusal.message.clone());
            }
            progress.write("error", &refusal.message);
        }
        result
    }

    async fn replace(&self, progress: &mut Progress<'_>) -> Result<(), Refusal> {
        if !self.socket.exists() {
            return Err(Refusal::new(500, "当前容器未挂载 Docker socket（/var/run/docker.sock），无法在设置页执行完整镜像更新。请在宿主机重新创建容器并挂载该 socket，或直接在宿主机执行 docker compose pull && docker compose up -d。"));
        }
        let container = self.own_container().await?;
        let new_image = image(progress.version);
        self.pull(
            progress,
            &new_image,
            PULL,
            &format!("正在拉取 Docker 镜像 {new_image}..."),
            "镜像拉取失败",
        )
        .await?;
        progress.logs.push(format!("镜像 {new_image} 拉取完成。"));
        progress.write("installing", "正在准备 Docker helper...");
        let present = self
            .run(
                &["image", "inspect", HELPER_IMAGE].map(str::to_owned),
                SHORT,
            )
            .await;
        if present.is_ok_and(|output| output.success()) {
            progress.logs.push("Docker helper 镜像已存在。".to_owned());
        } else {
            let message = "正在拉取 Docker helper 镜像...";
            let failure = "无法拉取 helper 镜像";
            self.pull(progress, HELPER_IMAGE, PULL_HELPER, message, failure)
                .await?;
        }
        self.launch(progress, &container, &new_image).await
    }

    /// 找到本容器并读出配置。
    async fn own_container(&self) -> Result<Container, Refusal> {
        for id in container_ids() {
            match self.run(&["inspect".to_owned(), id], SHORT).await {
                Ok(output) if output.success() => match Container::parse(&output.stdout) {
                    Ok(container) => return Ok(container),
                    Err(error) => tracing::warn!(error, "cannot read the container settings"),
                },
                Ok(_) => {}
                Err(ProcError::Spawn(_)) => return Err(Refusal::new(500, "当前镜像未包含 Docker CLI，无法在设置页内执行完整镜像更新。请在宿主机执行 docker compose pull && docker compose up -d（或按你原来的 docker run 方式重建容器）；如果希望以后在设置页直接完成完整镜像更新，请用 INCLUDE_DOCKER_CLI=true 重新构建镜像。")),
                Err(error) => tracing::warn!(%error, "cannot inspect the container"),
            }
        }
        Err(Refusal::new(500, "Cannot inspect running container. Ensure docker.sock is mounted and the container is running."))
    }

    async fn run(
        &self,
        arguments: &[String],
        limit: Duration,
    ) -> Result<mt_proc::Output, ProcError> {
        let spec = Spec::new(&self.program, arguments).with_timeout(Some(limit));
        self.processes.run(spec).await
    }

    /// 拉取镜像，输出逐行写进状态。
    async fn pull(
        &self,
        progress: &mut Progress<'_>,
        image: &str,
        limit: Duration,
        message: &str,
        failure: &str,
    ) -> Result<(), Refusal> {
        progress.logs.push(format!("$ docker pull {image}"));
        progress.write("downloading", message);
        let spec = Spec::new(&self.program, ["pull", image]).with_stderr_limit(8 * 1024);
        let started = self.processes.stream(&spec).await;
        let running = started.map_err(|error| Refusal::new(500, format!("更新失败: {error}")))?;
        let pulled = tokio::time::timeout(limit, follow(running, progress, message)).await;
        let succeeded = pulled
            .map_err(|_| Refusal::new(502, TIMED_OUT))?
            .map_err(|error| Refusal::new(500, format!("更新失败: {error}")))?;
        if succeeded {
            Ok(())
        } else {
            let lines = progress.last_lines();
            Err(Refusal::new(502, format!("{failure}: {lines}")))
        }
    }

    async fn launch(
        &self,
        progress: &mut Progress<'_>,
        container: &Container,
        new_image: &str,
    ) -> Result<(), Refusal> {
        let (script, step, message) = match container.compose_project() {
            Some(project) => (
                compose(container, project, new_image),
                "正在通过 docker compose 启动新版本容器。",
                "正在执行 Docker Compose 更新，服务将短暂重启...",
            ),
            None => (
                swap(container, &run_command(container, new_image)),
                "正在通过 docker run 启动新版本容器。",
                "正在执行 Docker 容器替换，服务将短暂重启...",
            ),
        };
        let command = helper_command(log_mount(container, &self.data), script);
        progress.logs.push(step.to_owned());
        let shown = redact::helper_command(&command);
        progress.logs.push(format!("$ {shown}"));
        // 助手容器一启动就可能停掉本进程，状态必须先写好。
        progress.write("restarting", message);
        let failed = |detail: String| {
            let detail = redact::text(&detail);
            Refusal::new(
                500,
                format!("无法启动更新助手容器，当前服务未受影响。{detail}"),
            )
        };
        match self.run(&command[1..], LAUNCH).await {
            Ok(output) if output.success() => Ok(()),
            Ok(output) => Err(failed(output.stderr.to_string())),
            Err(error) => Err(failed(error.to_string())),
        }
    }
}

/// 把标准输出逐行写进状态，结束后补上标准错误。返回是否成功。
async fn follow(
    running: Running,
    progress: &mut Progress<'_>,
    message: &str,
) -> Result<bool, ProcError> {
    let mut output = BufReader::new(running);
    let mut line = Vec::new();
    while output
        .read_until(b'\n', &mut line)
        .await
        .map_err(ProcError::Io)?
        > 0
    {
        add_lines(&mut progress.logs, &String::from_utf8_lossy(&line));
        progress.write("downloading", message);
        line.clear();
    }
    let exit = output.into_inner().finish().await?;
    add_lines(&mut progress.logs, exit.stderr.as_str());
    Ok(exit.code == Some(0))
}

fn add_lines(logs: &mut Vec<String>, text: &str) {
    let lines = text.split(['\r', '\n']).map(str::trim);
    logs.extend(lines.filter(|line| !line.is_empty()).map(redact::text));
}

/// 助手容器用 `-d` 启动，与本进程的死活无关。
pub fn helper_command(log_mount: Option<String>, script: String) -> Vec<String> {
    let socket = "/var/run/docker.sock:/var/run/docker.sock";
    let mut command = ["docker", "run", "-d", "--rm", "-v", socket]
        .map(str::to_owned)
        .to_vec();
    if let Some(mount) = log_mount {
        command.extend(["-v".to_owned(), mount]);
    }
    command.extend([HELPER_IMAGE, "sh", "-c"].map(str::to_owned));
    command.push(script);
    command
}

/// 把数据目录也挂进助手容器，换容器失败时才有日志可查。
pub fn log_mount(container: &Container, data: &Path) -> Option<String> {
    let mut mounts = container.replayed_mounts();
    let mount = mounts.find(|mount| Path::new(mount.destination) == data)?;
    Some(format!("{}:{LOG_MOUNT}", mount.source))
}

/// 本容器可能的标识，依次尝试。
fn container_ids() -> Vec<String> {
    let read = |file: &str| std::fs::read_to_string(file).unwrap_or_default();
    let cgroup = read("/proc/self/cgroup");
    let ids = cgroup.split(['/', '\n']).filter_map(|part| {
        let id = part.strip_prefix("docker-").unwrap_or(part);
        let id = id.strip_suffix(".scope").unwrap_or(id);
        (id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit())).then(|| id.to_owned())
    });
    let mut ids: Vec<_> = ids.take(1).collect();
    let hostname = read("/proc/sys/kernel/hostname").trim().to_owned();
    ids.extend([hostname, "mediatree".to_owned()]);
    ids.retain(|id| !id.is_empty());
    ids
}

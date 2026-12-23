use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::TruncatedStderr;

/// Python 各处 `subprocess` 调用的超时。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts;

impl Timeouts {
    /// 播放信息的 ffprobe（`stream.py:_cached_probe`）。
    pub const PROBE: Duration = Duration::from_secs(10);
    /// 字幕轨的 ffprobe（`subtitles.py:get_subtitle_tracks`）。
    pub const PROBE_SUBTITLES: Duration = Duration::from_secs(15);
    /// 字幕提取与转换。
    pub const SUBTITLE: Duration = Duration::from_secs(30);
    /// 续播截图。
    pub const CONTINUE_SNAPSHOT: Duration = Duration::from_secs(25);
    /// 视频剧照。
    pub const VIDEO_STILL: Duration = Duration::from_secs(20);
}

#[derive(Debug)]
pub enum ProcError {
    /// 程序不存在或不可执行。
    Spawn(io::Error),
    /// 超时。整个进程组已经回收。
    Timeout {
        timeout: Duration,
        stderr: TruncatedStderr,
    },
    /// 读取输出或等待退出失败。
    Io(io::Error),
}

impl std::fmt::Display for ProcError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn(error) => write!(formatter, "cannot start the process: {error}"),
            Self::Timeout { timeout, stderr } => write!(
                formatter,
                "process timed out after {timeout:?}; stderr: {stderr}"
            ),
            Self::Io(error) => write!(formatter, "i/o error: {error}"),
        }
    }
}

impl std::error::Error for ProcError {}

/// 要运行的程序。参数以数组传递，不经过 shell。
#[derive(Debug, Clone)]
pub struct Spec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    /// 只对收集输出的 `run` 生效；流式输出由持有者决定何时结束。
    pub timeout: Option<Duration>,
    pub max_stdout: usize,
    pub max_stderr: usize,
}

impl Spec {
    /// 默认 15 秒超时，stdout 上限 8 MiB，stderr 保留前 500 字节。
    #[must_use]
    pub fn new(
        program: impl Into<String>,
        args: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            cwd: None,
            env: Vec::new(),
            timeout: Some(Timeouts::PROBE_SUBTITLES),
            max_stdout: 8 * 1024 * 1024,
            max_stderr: 500,
        }
    }

    /// `ffprobe`，15 秒超时。
    #[must_use]
    pub fn ffprobe(args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new("ffprobe", args)
    }

    /// `ffmpeg`，20 秒超时（截图的预设；流式转码不受超时限制）。
    #[must_use]
    pub fn ffmpeg(args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::new("ffmpeg", args).with_timeout(Some(Timeouts::VIDEO_STILL))
    }

    #[must_use]
    pub fn with_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    #[must_use]
    pub fn with_stderr_limit(mut self, limit: usize) -> Self {
        self.max_stderr = limit;
        self
    }

    #[must_use]
    pub fn with_stdout_limit(mut self, limit: usize) -> Self {
        self.max_stdout = limit;
        self
    }

    #[must_use]
    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    /// 追加环境变量；其余继承自本进程。
    #[must_use]
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    pub(crate) fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // 平台内部凭据（CCR-009 §1）不交给外部程序。
            .env_remove("MT_INTERNAL_TOKEN")
            .env_remove("MT_INTERNAL_ROOT")
            .envs(self.env.iter().map(|(key, value)| (key, value)));
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }
        command
    }
}

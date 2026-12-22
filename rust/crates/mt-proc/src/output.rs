use std::future::{pending, poll_fn};
use std::io;
use std::os::fd::OwnedFd;
use std::pin::{pin, Pin};
use std::process::ExitStatus;
use std::task::{ready, Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::net::unix::pipe;
use tokio::sync::{oneshot, OwnedSemaphorePermit};

use crate::group::{self, Guard};
use crate::{ProcError, Spec};

/// 进程组回收后还等多久管道关闭。只有脱离了进程组的后代会让它用满。
const DRAIN_GRACE: Duration = Duration::from_secs(1);

const CHUNK: usize = 64 * 1024;

/// stderr 的开头部分，超出上限时按 UTF-8 边界截断并注明。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TruncatedStderr {
    text: String,
    dropped: usize,
}

impl TruncatedStderr {
    /// 保留不超过 `limit` 字节。
    #[must_use]
    pub fn new(text: &str, limit: usize) -> Self {
        let end = text.floor_char_boundary(limit);
        Self {
            text: text[..end].to_string(),
            dropped: text.len() - end,
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// 丢弃的字节数。
    #[must_use]
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    #[must_use]
    pub fn was_truncated(&self) -> bool {
        self.dropped > 0
    }
}

impl std::fmt::Display for TruncatedStderr {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.text)?;
        if self.dropped > 0 {
            write!(formatter, " ...[{} bytes truncated]", self.dropped)?;
        }
        Ok(())
    }
}

/// `run` 的结果。非零退出码不是错误，由调用方判断。
#[derive(Debug, Clone)]
pub struct Output {
    pub stdout: Vec<u8>,
    /// stdout 超过上限，后面的内容已丢弃。
    pub stdout_truncated: bool,
    pub stderr: TruncatedStderr,
    /// 被信号终止时为 `None`。
    pub code: Option<i32>,
}

impl Output {
    #[must_use]
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    #[must_use]
    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).to_string()
    }
}

/// 流式进程的退出结果。
#[derive(Debug, Clone)]
pub struct Exit {
    /// 被信号终止时为 `None`。
    pub code: Option<i32>,
    pub stderr: TruncatedStderr,
}

/// 一条管道：保留前 `limit` 字节，其余读出后丢弃，进程不会因为管道写满而卡住。
struct Capture {
    pipe: pipe::Receiver,
    limit: usize,
    kept: Vec<u8>,
    dropped: usize,
}

impl Capture {
    fn new(pipe: impl Into<OwnedFd>, limit: usize) -> io::Result<Self> {
        Ok(Self {
            pipe: pipe::Receiver::from_owned_fd(pipe.into())?,
            limit,
            kept: Vec::new(),
            dropped: 0,
        })
    }

    /// 读到管道关闭为止。
    fn poll_drain(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut chunk = [0_u8; 8 * 1024];
        loop {
            let mut buffer = ReadBuf::new(&mut chunk);
            ready!(Pin::new(&mut self.pipe).poll_read(context, &mut buffer))?;
            let read = buffer.filled();
            if read.is_empty() {
                return Poll::Ready(Ok(()));
            }
            let keep = read.len().min(self.limit - self.kept.len());
            self.kept.extend_from_slice(&read[..keep]);
            self.dropped += read.len() - keep;
        }
    }

    fn text(&self) -> TruncatedStderr {
        let mut text = TruncatedStderr::new(&String::from_utf8_lossy(&self.kept), self.limit);
        text.dropped += self.dropped;
        text
    }
}

/// 运行中的进程，stdout 以字节流读出（`AsyncRead` 或 `Stream`）。
///
/// 丢弃它就停止整个进程组，2 秒内回收完毕。
pub struct Running {
    stdout: Capture,
    stderr: Capture,
    exit: oneshot::Receiver<io::Result<ExitStatus>>,
    guard: Guard,
}

impl Running {
    pub(crate) async fn start(
        spec: &Spec,
        slot: Option<OwnedSemaphorePermit>,
    ) -> Result<Self, ProcError> {
        let started = group::start(spec.command(), slot)
            .await
            .map_err(ProcError::Spawn)?;
        Ok(Self {
            stdout: Capture::new(started.stdout, 0).map_err(ProcError::Io)?,
            stderr: Capture::new(started.stderr, spec.max_stderr).map_err(ProcError::Io)?,
            exit: started.exit,
            guard: started.guard,
        })
    }

    /// 等进程自己结束，取得退出码与 stderr。尚未读取的 stdout 会被丢弃。
    pub async fn finish(mut self) -> Result<Exit, ProcError> {
        let status = self.settle(None).await?;
        Ok(Exit {
            code: status.code(),
            stderr: self.stderr.text(),
        })
    }

    pub(crate) async fn collect(mut self, spec: &Spec) -> Result<Output, ProcError> {
        self.stdout.limit = spec.max_stdout;
        let status = self.settle(spec.timeout).await?;
        Ok(Output {
            code: status.code(),
            stderr: self.stderr.text(),
            stdout_truncated: self.stdout.dropped > 0,
            stdout: self.stdout.kept,
        })
    }

    /// 并行排空两条管道，直到进程组回收。超时后先停止进程组，停止期间继续排空。
    async fn settle(&mut self, timeout: Option<Duration>) -> Result<ExitStatus, ProcError> {
        let (mut closed, mut timed_out) = (false, false);
        let mut deadline = pin!(async {
            match timeout {
                Some(timeout) => tokio::time::sleep(timeout).await,
                None => pending().await,
            }
        });
        let (stdout, stderr) = (&mut self.stdout, &mut self.stderr);
        let mut drained = pin!(poll_fn(|context| {
            let stdout = stdout.poll_drain(context)?;
            let stderr = stderr.poll_drain(context)?;
            if stdout.is_ready() && stderr.is_ready() {
                Poll::Ready(io::Result::Ok(()))
            } else {
                Poll::Pending
            }
        }));
        let status = loop {
            tokio::select! {
                status = &mut self.exit => break status,
                result = &mut drained, if !closed => {
                    result.map_err(ProcError::Io)?;
                    closed = true;
                }
                () = &mut deadline, if !timed_out => {
                    self.guard.stop();
                    timed_out = true;
                }
            }
        };
        if !closed {
            if let Ok(result) = tokio::time::timeout(DRAIN_GRACE, drained).await {
                result.map_err(ProcError::Io)?;
            }
        }
        match timeout {
            Some(timeout) if timed_out => Err(ProcError::Timeout {
                timeout,
                stderr: self.stderr.text(),
            }),
            _ => status
                .unwrap_or_else(|_| Err(io::Error::other("the process supervisor stopped")))
                .map_err(ProcError::Io),
        }
    }
}

impl AsyncRead for Running {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        // 顺带排空 stderr，它写满时 stdout 也会停住。
        let _ = this.stderr.poll_drain(context);
        Pin::new(&mut this.stdout.pipe).poll_read(context, buffer)
    }
}

impl futures_core::Stream for Running {
    type Item = io::Result<Bytes>;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut chunk = vec![0_u8; CHUNK];
        let mut buffer = ReadBuf::new(&mut chunk);
        ready!(self.poll_read(context, &mut buffer))?;
        let read = buffer.filled().len();
        chunk.truncate(read);
        Poll::Ready((read > 0).then(|| Ok(chunk.into())))
    }
}

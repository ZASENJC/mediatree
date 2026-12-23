use std::io;
use std::sync::Arc;

use tokio::sync::Semaphore;

use crate::{Output, ProcError, Running, Spec};

/// 一类外部进程的并发名额。克隆共享同一份名额；进程回收后名额才归还。
#[derive(Debug, Clone)]
pub struct Pool {
    slots: Arc<Semaphore>,
    limit: usize,
}

impl Pool {
    #[must_use]
    pub fn new(limit: usize) -> Self {
        let limit = limit.min(Semaphore::MAX_PERMITS);
        Self {
            slots: Arc::new(Semaphore::new(limit)),
            limit,
        }
    }

    /// ffprobe：同时 4 个。
    #[must_use]
    pub fn probe() -> Self {
        Self::new(4)
    }

    /// 截图 ffmpeg：同时 2 个。
    #[must_use]
    pub fn stills() -> Self {
        Self::new(2)
    }

    /// 转码：不限并发，只计数。
    #[must_use]
    pub fn transcode() -> Self {
        Self::new(Semaphore::MAX_PERMITS)
    }

    /// 尚未回收的进程数。
    #[must_use]
    pub fn active(&self) -> usize {
        self.limit - self.slots.available_permits()
    }

    /// 等到名额后运行到结束并收集输出。超时从进程启动算起；丢弃这个 future 会停止进程组。
    pub async fn run(&self, spec: Spec) -> Result<Output, ProcError> {
        self.stream(&spec).await?.collect(&spec).await
    }

    /// 等到名额后启动进程，stdout 以流的形式交给调用方。
    pub async fn stream(&self, spec: &Spec) -> Result<Running, ProcError> {
        let slot = Arc::clone(&self.slots)
            .acquire_owned()
            .await
            .map_err(|error| ProcError::Io(io::Error::other(error)))?;
        Running::start(spec, Some(slot)).await
    }
}

/// 阻塞地运行一个进程，不占名额。供没有异步环境的启动代码使用。
pub fn run(spec: Spec) -> Result<Output, ProcError> {
    let work = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(ProcError::Io)?
            .block_on(async { Running::start(&spec, None).await?.collect(&spec).await })
    };
    // 单独的线程：调用方可能正处在另一个 tokio 运行时里，不能就地 `block_on`。
    std::thread::scope(|scope| scope.spawn(work).join()).unwrap_or_else(|_| {
        Err(ProcError::Io(io::Error::other(
            "the process runner panicked",
        )))
    })
}

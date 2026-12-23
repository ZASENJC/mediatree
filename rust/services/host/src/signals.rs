//! The two signals that ask the program to stop.

use tokio::signal::unix::{signal, Signal, SignalKind};

/// Listens from its creation on, so that a request during start-up is not lost.
#[derive(Debug)]
pub(crate) struct Stopping {
    terminate: Signal,
    interrupt: Signal,
}

impl Stopping {
    /// # Errors
    ///
    /// An operator-facing reason.
    pub(crate) fn new() -> Result<Self, String> {
        let failed = |error: std::io::Error| format!("无法接收停止信号：{error}");
        Ok(Self {
            terminate: signal(SignalKind::terminate()).map_err(failed)?,
            interrupt: signal(SignalKind::interrupt()).map_err(failed)?,
        })
    }

    pub(crate) async fn requested(&mut self) {
        tokio::select! {
            _ = self.terminate.recv() => {}
            _ = self.interrupt.recv() => {}
        }
    }
}

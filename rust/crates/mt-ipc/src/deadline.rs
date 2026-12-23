use std::{future::Future, io, time::Duration};
use tokio::time::Instant;

use crate::IpcError;

pub(crate) fn after(now: Instant, budget: Duration) -> Result<Instant, IpcError> {
    now.checked_add(budget).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "IPC timeout out of range").into()
    })
}

fn expired() -> IpcError {
    io::Error::new(io::ErrorKind::TimedOut, "IPC deadline elapsed").into()
}

pub(crate) fn check(deadline: Instant) -> Result<(), IpcError> {
    if Instant::now() >= deadline {
        Err(expired())
    } else {
        Ok(())
    }
}

pub(crate) async fn until<T>(
    deadline: Instant,
    operation: impl Future<Output = Result<T, IpcError>>,
) -> Result<T, IpcError> {
    check(deadline)?;
    // Give expiry priority when socket readiness and the timer wake together.
    let result = tokio::select! {
        biased;
        _ = tokio::time::sleep_until(deadline) => return Err(expired()),
        result = operation => result,
    };
    check(deadline)?;
    result
}

/// The original blocking API is also called from inside host's Tokio runtime.
/// Join before returning so no operation or borrowed request outlives the caller.
pub(crate) fn blocking<T: Send>(
    operation: impl Future<Output = Result<T, IpcError>> + Send,
) -> Result<T, IpcError> {
    let run = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()?
            .block_on(operation)
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return run();
    }
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .spawn_scoped(scope, run)?
            .join()
            .map_err(|_| io::Error::other("IPC runtime thread panicked"))?
    })
}

//! When to look at a library again.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

#[cfg(target_os = "linux")]
use tokio::time::Instant;

/// The longest time between two looks, whatever the kernel reports or the library costs.
const LONGEST: Duration = Duration::from_secs(60);
/// Looking may take this fraction of the time; a large library on a network drive is slow.
const REST_PER_LOOK: u32 = 20;
/// How often to ask the kernel for notifications.
#[cfg(target_os = "linux")]
const CHECK: Duration = Duration::from_secs(1);
/// Changes come in groups, so there is no point in looking after the first one.
pub(crate) const QUIET: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub(crate) enum Wake {
    Poll(Duration),
    #[cfg(target_os = "linux")]
    Native(Arc<native::Notifications>),
}

impl Wake {
    pub(crate) fn new(native: bool, poll_delay: Duration) -> Self {
        #[cfg(target_os = "linux")]
        if native {
            match native::Notifications::new() {
                Ok(notifications) => return Self::Native(Arc::new(notifications)),
                Err(error) => tracing::warn!(%error, "no change notifications; polling instead"),
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = native;
        Self::Poll(poll_delay)
    }

    /// Asks for notifications about a folder that is about to be read.
    pub(crate) fn enter(&self, folder: &Path) {
        match self {
            Self::Poll(_) => {}
            #[cfg(target_os = "linux")]
            Self::Native(notifications) => notifications.add(folder),
        }
    }

    /// Falls back to polling once the kernel has refused to watch more folders.
    pub(crate) fn check(&mut self, poll_delay: Duration) {
        #[cfg(target_os = "linux")]
        if let Self::Native(notifications) = self {
            if notifications.is_exhausted() {
                tracing::warn!(
                    "too many folders for change notifications (fs.inotify.max_user_watches); \
                     polling instead"
                );
                *self = Self::Poll(poll_delay);
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = poll_delay;
    }

    /// Waits until the next look is due. The last one took `look`.
    pub(crate) async fn next(&self, look: Duration) {
        let rest = (look * REST_PER_LOOK).min(LONGEST);
        match self {
            Self::Poll(delay) => tokio::time::sleep(rest.max(*delay)).await,
            #[cfg(target_os = "linux")]
            Self::Native(notifications) => {
                let limit = Instant::now() + LONGEST;
                while Instant::now() < limit {
                    tokio::time::sleep(CHECK).await;
                    if notifications.take() {
                        tokio::time::sleep(rest.max(QUIET)).await;
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod native {
    use std::io;
    use std::os::fd::OwnedFd;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
    use rustix::io::Errno;

    #[derive(Debug)]
    pub(crate) struct Notifications {
        queue: OwnedFd,
        exhausted: AtomicBool,
    }

    impl Notifications {
        pub(super) fn new() -> io::Result<Self> {
            Ok(Self {
                queue: inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?,
                exhausted: AtomicBool::new(false),
            })
        }

        /// Watching a folder again changes nothing, and a deleted one is forgotten by itself.
        pub(super) fn add(&self, folder: &Path) {
            let events = WatchFlags::CREATE
                | WatchFlags::DELETE
                | WatchFlags::MOVED_FROM
                | WatchFlags::MOVED_TO
                | WatchFlags::CLOSE_WRITE
                | WatchFlags::DELETE_SELF
                | WatchFlags::ONLYDIR;
            if inotify::add_watch(&self.queue, folder, events) == Err(Errno::NOSPC) {
                self.exhausted.store(true, Ordering::Relaxed);
            }
        }

        pub(super) fn is_exhausted(&self) -> bool {
            self.exhausted.load(Ordering::Relaxed)
        }

        /// Whether anything has happened since the last call. What it was shows the next look.
        pub(super) fn take(&self) -> bool {
            let mut events = [0; 4096];
            let mut has_events = false;
            while rustix::io::read(&self.queue, &mut events).is_ok_and(|len| len > 0) {
                has_events = true;
            }
            has_events
        }
    }
}

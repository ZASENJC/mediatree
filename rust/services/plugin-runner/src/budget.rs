use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const SLOT_BYTES: u64 = 32 * 1024 * 1024;
const SLOTS: u32 = 16;
const POLL: Duration = Duration::from_millis(20);

/// The 512 MiB that the running calls of all uploaded plugins share, handed out in slots.
///
/// Every plugin has its own process, so a slot is a lock on a file they share; the system
/// releases it even when a process is killed.
#[derive(Debug)]
pub struct Budget {
    /// Queues this process's own calls, and is the only limit without a shared directory.
    own: Arc<Semaphore>,
    directory: Option<PathBuf>,
}

/// Slots held for one call.
#[derive(Debug)]
pub struct Reservation {
    _own: Option<OwnedSemaphorePermit>,
    _locks: Vec<File>,
}

impl Budget {
    pub fn new(directory: Option<PathBuf>) -> Self {
        Self {
            own: Arc::new(Semaphore::new(SLOTS as usize)),
            directory,
        }
    }

    /// Waits until a call of a plugin limited to `memory_bytes` fits.
    ///
    /// # Errors
    ///
    /// When the shared directory cannot be used.
    pub async fn reserve(&self, memory_bytes: u64) -> io::Result<Reservation> {
        let slots = slots_for(memory_bytes);
        let own = Arc::clone(&self.own).acquire_many_owned(slots).await.ok();
        let locks = match &self.directory {
            Some(directory) => collect(directory, slots as usize).await?,
            None => Vec::new(),
        };
        Ok(Reservation {
            _own: own,
            _locks: locks,
        })
    }
}

/// One slot more than the plugin's own memory: the host holds up to 16 MiB taken from the
/// plugin and as much JSON made from it.
fn slots_for(memory_bytes: u64) -> u32 {
    let own = memory_bytes.div_ceil(SLOT_BYTES).saturating_add(1);
    u32::try_from(own).unwrap_or(SLOTS).min(SLOTS)
}

async fn collect(directory: &Path, slots: usize) -> io::Result<Vec<File>> {
    std::fs::create_dir_all(directory)?;
    let open = |name: &str| File::create(directory.join(name));
    // Only one call at a time collects slots. Two would wait for each other's, and small
    // calls would keep overtaking a large one.
    let turn = open("turn")?;
    while !try_lock(&turn)? {
        tokio::time::sleep(POLL).await;
    }
    let mut free = (0..SLOTS)
        .map(|number| open(&number.to_string()))
        .collect::<io::Result<Vec<_>>>()?;
    let mut held = Vec::new();
    loop {
        let mut taken = Vec::new();
        for file in free {
            if held.len() < slots && try_lock(&file)? {
                held.push(file);
            } else {
                taken.push(file);
            }
        }
        if held.len() == slots {
            return Ok(held);
        }
        free = taken;
        tokio::time::sleep(POLL).await;
    }
}

/// Some network filesystems have no locks; there each process keeps to the limit alone.
fn try_lock(file: &File) -> io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) if error.kind() == io::ErrorKind::Unsupported => Ok(true),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    async fn within(budget: &Budget, memory_bytes: u64, wait: u64) -> Option<Reservation> {
        let reserve = budget.reserve(memory_bytes);
        let reserved = tokio::time::timeout(Duration::from_millis(wait), reserve).await;
        reserved.ok().map(Result::unwrap)
    }

    #[test]
    fn a_call_reserves_its_memory_and_the_hosts_share() {
        assert_eq!(slots_for(1), 2);
        assert_eq!(slots_for(64 * MIB), 3);
        assert_eq!(slots_for(256 * MIB), 9);
        assert_eq!(slots_for(u64::MAX), SLOTS);
    }

    #[tokio::test]
    async fn processes_share_one_limit() {
        let directory = tempfile::tempdir().unwrap();
        let shared = || Budget::new(Some(directory.path().join("memory")));
        let (one, other) = (shared(), shared());
        let large = within(&one, 256 * MIB, 1000).await.unwrap();
        assert!(within(&other, 256 * MIB, 200).await.is_none());
        // Nothing is left behind by the call that gave up.
        let small = within(&other, 192 * MIB, 1000).await.unwrap();
        assert!(within(&one, MIB, 200).await.is_none());
        drop(large);
        assert!(within(&other, 256 * MIB, 1000).await.is_some());
        drop(small);
    }

    #[tokio::test]
    async fn a_large_call_is_not_overtaken_forever() {
        let directory = tempfile::tempdir().unwrap();
        let shared = || Budget::new(Some(directory.path().to_path_buf()));
        let (one, other) = (shared(), shared());
        let first = within(&one, 192 * MIB, 1000).await.unwrap();
        let second = within(&one, 192 * MIB, 1000).await.unwrap();
        let large = tokio::spawn(async move { within(&other, 256 * MIB, 5000).await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(first);
        // Nine slots are free or held by the waiting call: a newcomer has to queue behind it.
        assert!(within(&one, 192 * MIB, 200).await.is_none());
        drop(second);
        assert!(large.await.unwrap().is_some());
    }

    #[tokio::test]
    async fn a_single_process_is_limited_without_a_shared_directory() {
        let budget = Budget::new(None);
        let _large = within(&budget, 256 * MIB, 100).await.unwrap();
        assert!(within(&budget, 256 * MIB, 100).await.is_none());
    }
}

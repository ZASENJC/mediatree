use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mt_fs::{read_capped, write_atomic_with, Contained, Root};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Entries are checked against the limits after this many writes, or sooner when what was
/// written since the last check could exceed the quota.
const SWEEP_EVERY: u32 = 64;

/// Now, in seconds since the Unix epoch.
pub trait Clock: Send + Sync + std::fmt::Debug {
    fn now(&self) -> u64;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs())
    }
}

/// How much one plugin may keep on disk.
#[derive(Debug, Clone, Copy)]
pub struct Quota {
    pub entries: usize,
    pub bytes: u64,
    pub entry_bytes: usize,
}

impl Default for Quota {
    fn default() -> Self {
        Self {
            entries: 20_000,
            bytes: 256 * 1024 * 1024,
            entry_bytes: 4 * 1024 * 1024,
        }
    }
}

/// One plugin's cache: a directory with one file per key, disposable at any time.
///
/// A file's modification time is the moment it expires, which lets a sweep work from
/// directory listings alone.
#[derive(Debug)]
pub struct Cache {
    root: Root,
    quota: Quota,
    /// Held around every change. The file lock covers the other process that shares the
    /// directory while a new generation of the plugin takes over.
    writer: Mutex<Writer>,
}

#[derive(Debug)]
struct Writer {
    lock: File,
    since_sweep: u32,
    /// The size found by the last sweep plus everything written since.
    bytes: u64,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    key: String,
    value: String,
    stored_at: u64,
    ttl_secs: u64,
}

impl Entry {
    /// Python keeps an entry through the last second of its lifetime.
    fn is_live(&self, now: u64) -> bool {
        now.saturating_sub(self.stored_at) <= self.ttl_secs && !is_empty(&self.value)
    }
}

impl Cache {
    pub fn open(directory: &Path, quota: Quota, now: u64) -> io::Result<Self> {
        std::fs::create_dir_all(directory)?;
        let root = Root::new(directory).map_err(io::Error::other)?;
        let lock = File::create(directory.join(".lock"))?;
        let cache = Self {
            root,
            quota,
            writer: Mutex::new(Writer {
                lock,
                since_sweep: 0,
                bytes: 0,
            }),
        };
        cache.exclusively(|writer| cache.sweep(writer, now))?;
        Ok(cache)
    }

    pub fn get(&self, key: &str, now: u64) -> io::Result<Option<String>> {
        match self.read(key)? {
            Some(entry) if entry.is_live(now) => Ok(Some(entry.value)),
            Some(_) => {
                // Read again under the lock: a fresh entry may have replaced this one.
                self.exclusively(|_| match self.read(key)? {
                    Some(entry) if entry.is_live(now) => Ok(Some(entry.value)),
                    _ => self.remove(key).map(|()| None),
                })
            }
            None => Ok(None),
        }
    }

    /// Stores `value`, or deletes the entry when it is empty.
    pub fn put(&self, key: &str, value: String, ttl_secs: u64, now: u64) -> io::Result<Stored> {
        if is_empty(&value) {
            return self
                .exclusively(|_| self.remove(key))
                .map(|()| Stored::Deleted);
        }
        let too_large = || io::Error::other("条目过大");
        if key.len() + value.len() > self.quota.entry_bytes {
            return Err(too_large());
        }
        let entry = serde_json::to_vec(&Entry {
            key: key.to_string(),
            value,
            stored_at: now,
            ttl_secs,
        })?;
        if entry.len() > self.quota.entry_bytes {
            return Err(too_large());
        }
        let expires = UNIX_EPOCH + Duration::from_secs(now.saturating_add(ttl_secs));
        self.exclusively(|writer| {
            write_atomic_with(&self.file(key)?, 0o600, |file| {
                file.write_all(&entry)?;
                file.set_modified(expires)
            })?;
            writer.since_sweep += 1;
            writer.bytes += entry.len() as u64;
            if writer.since_sweep >= SWEEP_EVERY || writer.bytes > self.quota.bytes {
                self.sweep(writer, now)?;
            }
            Ok(Stored::Written)
        })
    }

    fn read(&self, key: &str) -> io::Result<Option<Entry>> {
        let contents = match self.root.resolve_existing(&name_of(key)) {
            Ok(file) => read_capped(&file, self.quota.entry_bytes),
            Err(mt_fs::PathError::NotFound) => return Ok(None),
            Err(error) => return Err(io::Error::other(error)),
        };
        match contents {
            Ok(contents) => Ok(serde_json::from_slice(&contents)
                .ok()
                .filter(|entry: &Entry| entry.key == key)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn file(&self, key: &str) -> io::Result<Contained> {
        self.root
            .resolve_for_create(&name_of(key))
            .map_err(io::Error::other)
    }

    fn remove(&self, key: &str) -> io::Result<()> {
        ignore_missing(std::fs::remove_file(self.root.as_path().join(name_of(key))))
    }

    fn exclusively<T>(&self, change: impl FnOnce(&mut Writer) -> io::Result<T>) -> io::Result<T> {
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        // Some network filesystems have no locks; the cache is still usable there.
        let locked = writer.lock.lock().is_ok();
        let result = change(&mut writer);
        if locked {
            let _ = writer.lock.unlock();
        }
        result
    }

    /// Deletes expired entries, then the ones closest to expiring until a tenth of the quota
    /// is free again. A temporary file found here was left by a crash: whoever writes one
    /// holds the lock until it is renamed.
    fn sweep(&self, writer: &mut Writer, now: u64) -> io::Result<()> {
        let now = UNIX_EPOCH + Duration::from_secs(now);
        let mut live = Vec::new();
        for file in std::fs::read_dir(self.root.as_path())? {
            let file = file?;
            let metadata = file.metadata()?;
            let path = file.path();
            let extension = path.extension().and_then(|it| it.to_str());
            if !metadata.is_file() || !matches!(extension, Some("json" | "tmp")) {
                continue;
            }
            if extension == Some("tmp") {
                ignore_missing(std::fs::remove_file(path))?;
                continue;
            }
            let expires = metadata.modified()?;
            if expires < now {
                ignore_missing(std::fs::remove_file(path))?;
            } else {
                live.push((expires, metadata.len(), path));
            }
        }
        let mut entries = live.len();
        let mut bytes: u64 = live.iter().map(|(_, size, _)| size).sum();
        if entries > self.quota.entries || bytes > self.quota.bytes {
            live.sort();
            for (_, size, path) in live {
                if entries <= self.quota.entries / 10 * 9 && bytes <= self.quota.bytes / 10 * 9 {
                    break;
                }
                ignore_missing(std::fs::remove_file(path))?;
                entries -= 1;
                bytes -= size;
            }
        }
        writer.since_sweep = 0;
        writer.bytes = bytes;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stored {
    Written,
    Deleted,
}

fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// FNV-1a. The key is stored in the file too, so a collision is a miss, not a wrong answer.
fn name_of(key: &str) -> String {
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}.json")
}

/// What Python's cache treats as "no result": `null`, `{}` and `[]`, but not `""`, `0` or
/// `false`.
fn is_empty(value: &str) -> bool {
    match serde_json::from_str(value) {
        Ok(Value::Null) => true,
        Ok(Value::Object(fields)) => fields.is_empty(),
        Ok(Value::Array(items)) => items.is_empty(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_000_000;

    fn small() -> Quota {
        Quota {
            entries: 20,
            bytes: 100_000,
            entry_bytes: 10_000,
        }
    }

    fn files(directory: &Path) -> usize {
        let names = std::fs::read_dir(directory).unwrap();
        names
            .filter(|it| it.as_ref().unwrap().path().extension().is_some())
            .count()
    }

    fn put(cache: &Cache, key: &str, value: &str, now: u64) -> Stored {
        cache.put(key, value.to_string(), 60, now).unwrap()
    }

    // DIFF-059: the boundary itself. `tests/processes.rs` covers time zones.
    #[test]
    fn values_live_through_their_last_second_and_then_leave_the_disk() {
        let directory = tempfile::tempdir().unwrap();
        let cache = Cache::open(directory.path(), small(), NOW).unwrap();
        put(&cache, "k", "\"v\"", NOW);
        let read = |now| cache.get("k", now).unwrap();
        assert_eq!(read(NOW + 60).as_deref(), Some("\"v\""));
        assert_eq!(files(directory.path()), 1);
        assert_eq!(read(NOW + 61), None);
        assert_eq!(files(directory.path()), 0);
    }

    #[test]
    fn empty_results_delete_and_falsy_values_do_not() {
        let directory = tempfile::tempdir().unwrap();
        let cache = Cache::open(directory.path(), small(), NOW).unwrap();
        for empty in ["null", "{}", "[]"] {
            assert_eq!(put(&cache, "k", "1", NOW), Stored::Written);
            assert_eq!(put(&cache, "k", empty, NOW), Stored::Deleted);
            assert_eq!(cache.get("k", NOW).unwrap(), None, "{empty}");
        }
        for value in ["\"\"", "0", "false", "[1]", "not json", ""] {
            assert_eq!(put(&cache, "k", value, NOW), Stored::Written);
            assert_eq!(cache.get("k", NOW).unwrap().as_deref(), Some(value));
        }
    }

    #[test]
    fn an_empty_result_written_by_an_older_version_is_a_miss() {
        let directory = tempfile::tempdir().unwrap();
        let cache = Cache::open(directory.path(), small(), NOW).unwrap();
        let old = serde_json::json!({"key": "k", "value": "{}", "stored_at": NOW, "ttl_secs": 60});
        std::fs::write(directory.path().join(name_of("k")), old.to_string()).unwrap();
        assert_eq!(cache.get("k", NOW).unwrap(), None);
        assert_eq!(files(directory.path()), 0);
    }

    #[test]
    fn a_damaged_file_and_another_keys_file_are_misses() {
        let directory = tempfile::tempdir().unwrap();
        let cache = Cache::open(directory.path(), small(), NOW).unwrap();
        let path = directory.path().join(name_of("k"));
        std::fs::write(&path, "{ truncated").unwrap();
        assert_eq!(cache.get("k", NOW).unwrap(), None);
        put(&cache, "other", "1", NOW);
        std::fs::rename(directory.path().join(name_of("other")), &path).unwrap();
        assert_eq!(cache.get("k", NOW).unwrap(), None);
        put(&cache, "k", "2", NOW);
        assert_eq!(cache.get("k", NOW).unwrap().as_deref(), Some("2"));
    }

    #[test]
    fn the_quota_holds_without_any_reads() {
        let directory = tempfile::tempdir().unwrap();
        let cache = Cache::open(directory.path(), small(), NOW).unwrap();
        for number in 0..SWEEP_EVERY {
            put(&cache, &format!("k{number}"), "1", NOW + u64::from(number));
        }
        // The last write swept: 18 of 20 entries are left, the newest among them.
        let now = NOW + u64::from(SWEEP_EVERY);
        assert_eq!(files(directory.path()), 18);
        assert!(cache.get("k63", now).unwrap().is_some());

        // Opening sweeps too, and here everything has expired.
        Cache::open(directory.path(), small(), now + 1000).unwrap();
        assert_eq!(files(directory.path()), 0);

        let large = "x".repeat(small().entry_bytes);
        assert!(cache.put("large", large, 60, NOW).is_err());
    }

    #[test]
    fn large_values_never_take_much_more_than_the_quota() {
        let directory = tempfile::tempdir().unwrap();
        let cache = Cache::open(directory.path(), small(), NOW).unwrap();
        let value = "x".repeat(9_000);
        for number in 0..SWEEP_EVERY - 1 {
            put(&cache, &format!("k{number}"), &value, NOW);
            let sizes = std::fs::read_dir(directory.path()).unwrap();
            let used: u64 = sizes.map(|it| it.unwrap().metadata().unwrap().len()).sum();
            assert!(used <= small().bytes, "{used} after {number}");
        }
    }

    #[test]
    fn a_file_left_by_a_crash_is_removed() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join(".mt-1-2a.tmp"), "half").unwrap();
        std::fs::write(directory.path().join("notes.txt"), "not ours").unwrap();
        Cache::open(directory.path(), small(), NOW).unwrap();
        assert!(!directory.path().join(".mt-1-2a.tmp").exists());
        assert!(directory.path().join("notes.txt").exists());
    }

    #[test]
    fn two_generations_writing_one_key_never_lose_the_fresh_value() {
        let directory = tempfile::tempdir().unwrap();
        let old = Cache::open(directory.path(), small(), NOW).unwrap();
        let new = Cache::open(directory.path(), small(), NOW).unwrap();
        std::thread::scope(|scope| {
            let old = &old;
            for round in 0..200_u64 {
                let now = NOW + round * 100;
                put(old, "k", "\"stale\"", now - 90);
                let reader = scope.spawn(move || old.get("k", now).unwrap());
                put(&new, "k", "\"fresh\"", now);
                let seen = reader.join().unwrap();
                assert!(seen.is_none() || seen.as_deref() == Some("\"fresh\""));
                assert_eq!(old.get("k", now).unwrap().as_deref(), Some("\"fresh\""));
            }
        });
    }
}

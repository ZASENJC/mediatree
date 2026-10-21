//! Plugin cache: the storage behind `cache-get` / `cache-put`.
//!
//! ## Why this is not SQLite
//!
//! `02-architecture.md` section 5 puts the plugin cache at
//! `data/plugins/cache/<name>.db` and notes it "可以随时丢弃". Red line 3 of
//! 06-collaboration.md forbids SQL (and `rusqlite`) outside
//! `services/storaged`, `crates/mt-store` and `services/host`, which
//! `cargo xtask check-sql` enforces on every source file. `plugin-runner` is a
//! service outside that list, so a SQLite-backed cache here would fail the DoD.
//!
//! The cache is therefore behind [`CacheStore`]: the shipped implementation
//! ([`FileCacheStore`]) is a directory of one JSON file per entry, which has the
//! same "throw it away any time" property, and a future `mt-store`-owned SQLite
//! backend can be dropped in without touching the host semantics below.
//!
//! ## Semantics (B4, frozen)
//!
//! * TTL is clamped by the manifest's `cache.max_ttl_secs`
//!   (`specs/tmdb.md` section 4.4: TMDB / Bangumi 168 h, Javdatabase 24 h).
//! * "Empty results are not cached" is implemented as **DELETE**, not as a
//!   skipped write (`database.py:1432-1435`).
//! * ⚠️ `""`, `0` and `false` are **not** empty and really reach storage: the
//!   Python predicate is `data is None or data == {} or data == []`, and
//!   `"" == {}`, `0 == {}`, `False == []` are all `False` (B4's eight-value
//!   table).
//! * Expiry compares against **UTC** (DIFF-059 fixes Python's local-time
//!   comparison).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Source of "now" for cache expiry. Injectable so the tests can move time
/// without sleeping for an hour.
pub trait Clock: Send + Sync + std::fmt::Debug {
    /// Seconds since the Unix epoch, UTC.
    fn now_unix(&self) -> u64;
}

/// The production clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0)
    }
}

/// One stored entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedValue {
    pub value: String,
    /// Unix seconds (UTC) at which the entry was written.
    pub stored_at: u64,
    /// Effective TTL after clamping.
    pub ttl_secs: u64,
}

impl CachedValue {
    /// Expired strictly after `ttl_secs`? Python's comparison is
    /// `now - fetched_at > timedelta(hours=max_hours)`, i.e. strictly greater,
    /// so an entry exactly at its TTL is still fresh.
    pub fn is_expired(&self, now: u64) -> bool {
        now.saturating_sub(self.stored_at) > self.ttl_secs
    }
}

/// Storage behind the two cache imports.
pub trait CacheStore: Send + Sync + std::fmt::Debug {
    /// `Ok(None)` means "no entry"; a broken entry is also `None`
    /// (`database.py:1419-1422` returns `None` on bad JSON and
    /// `D-B4-04` chooses to treat a bad timestamp as a miss).
    fn get(&self, key: &str) -> Result<Option<CachedValue>, String>;
    fn put(&self, key: &str, value: CachedValue) -> Result<(), String>;
    fn delete(&self, key: &str) -> Result<(), String>;
}

/// In-process store. Used by the tests and as a fallback when no cache
/// directory is configured.
#[derive(Debug, Default)]
pub struct MemoryCacheStore {
    entries: Mutex<HashMap<String, CachedValue>>,
}

impl MemoryCacheStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of stored rows — the assertion the cache tests need.
    pub fn len(&self) -> usize {
        self.entries.lock().expect("cache lock poisoned").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The raw stored string, bypassing expiry, so a test can prove that
    /// `""` / `0` / `false` really landed.
    pub fn peek(&self, key: &str) -> Option<String> {
        self.entries
            .lock()
            .expect("cache lock poisoned")
            .get(key)
            .map(|entry| entry.value.clone())
    }
}

impl CacheStore for MemoryCacheStore {
    fn get(&self, key: &str) -> Result<Option<CachedValue>, String> {
        Ok(self
            .entries
            .lock()
            .expect("cache lock poisoned")
            .get(key)
            .cloned())
    }

    fn put(&self, key: &str, value: CachedValue) -> Result<(), String> {
        self.entries
            .lock()
            .expect("cache lock poisoned")
            .insert(key.to_string(), value);
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        self.entries
            .lock()
            .expect("cache lock poisoned")
            .remove(key);
        Ok(())
    }
}

/// Durable, file-backed store: `<dir>/<fnv64(key)>.json`.
///
/// The hash is an implementation detail of the file name only; the full key is
/// stored inside the file and compared on read, so a hash collision is a cache
/// miss (and then an overwrite), never a wrong answer.
#[derive(Debug)]
pub struct FileCacheStore {
    dir: PathBuf,
}

impl FileCacheStore {
    /// Create the directory if needed.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self, String> {
        let dir = dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&dir)
            .map_err(|error| format!("无法创建插件缓存目录 {}：{error}", dir.display()))?;
        Ok(Self { dir })
    }

    fn path_for(&self, key: &str) -> PathBuf {
        self.dir
            .join(format!("{:016x}.json", fnv1a(key.as_bytes())))
    }

    /// Visible for the tests: the on-disk file for a key.
    pub fn path_of(&self, key: &str) -> PathBuf {
        self.path_for(key)
    }
}

impl CacheStore for FileCacheStore {
    fn get(&self, key: &str) -> Result<Option<CachedValue>, String> {
        let path = self.path_for(key);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("读取缓存条目失败：{error}")),
        };
        // A file that does not parse (truncated write, manual edit, hash
        // collision with another key) is a miss, and unlink it so the next call
        // does not trip over it again.
        let Some((stored_key, value, stored_at, ttl_secs)) = parse_entry(&text) else {
            let _ = std::fs::remove_file(&path);
            return Ok(None);
        };
        if stored_key != key {
            let _ = std::fs::remove_file(&path);
            return Ok(None);
        }
        Ok(Some(CachedValue {
            value,
            stored_at,
            ttl_secs,
        }))
    }

    fn put(&self, key: &str, value: CachedValue) -> Result<(), String> {
        let encoded = serde_json::json!({
            "key": key,
            "value": value.value,
            "stored_at": value.stored_at,
            "ttl_secs": value.ttl_secs,
        });
        let text = serde_json::to_string(&encoded).map_err(|error| error.to_string())?;
        let path = self.path_for(key);
        // Write-then-rename so a crash never leaves a half-written entry
        // (05-data-compat.md's atomic-write rule applied to the plugin cache).
        let temporary = path.with_extension("tmp");
        std::fs::write(&temporary, text).map_err(|error| format!("写入缓存条目失败：{error}"))?;
        std::fs::rename(&temporary, &path).map_err(|error| format!("提交缓存条目失败：{error}"))?;
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), String> {
        match std::fs::remove_file(self.path_for(key)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("删除缓存条目失败：{error}")),
        }
    }
}

fn parse_entry(text: &str) -> Option<(String, String, u64, u64)> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let object = value.as_object()?;
    Some((
        object.get("key")?.as_str()?.to_string(),
        object.get("value")?.as_str()?.to_string(),
        object.get("stored_at")?.as_u64()?,
        object.get("ttl_secs")?.as_u64()?,
    ))
}

/// FNV-1a 64: stable across runs and releases (unlike `DefaultHasher`), which
/// matters because the hash is part of an on-disk file name.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Is this payload the "empty result" that must not be cached?
///
/// Port of `database._is_empty_scraper_cache_payload` (`database.py:1401-1402`)
/// evaluated over the JSON text a plugin hands to `cache-put`:
/// `data is None or data == {} or data == []`.
///
/// ⚠️ `""`, `0` and `false` are **not** empty. Text that is not JSON at all is
/// also not empty: Python's comparison against `None` / `{}` / `[]` is `False`
/// for every non-container, so it is stored verbatim.
pub fn is_empty_payload(payload: &str) -> bool {
    match serde_json::from_str::<serde_json::Value>(payload) {
        Ok(serde_json::Value::Null) => true,
        Ok(serde_json::Value::Object(map)) => map.is_empty(),
        Ok(serde_json::Value::Array(items)) => items.is_empty(),
        Ok(_) => false,
        Err(_) => false,
    }
}

/// Clamp a caller TTL by the manifest ceiling. `ttl_secs == 0` means "no TTL
/// given", which is clamped up to the ceiling rather than stored as 0 (a zero
/// TTL would make every entry expire immediately and turn the cache into a
/// no-op).
pub fn clamp_ttl(requested: u32, max_ttl_secs: u64) -> u64 {
    if max_ttl_secs == 0 {
        return 0;
    }
    let requested = u64::from(requested);
    if requested == 0 {
        max_ttl_secs
    } else {
        requested.min(max_ttl_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_payload_matches_the_b4_eight_value_table() {
        // `None` / `{}` / `[]` -> empty (DELETE).
        assert!(is_empty_payload("null"));
        assert!(is_empty_payload("{}"));
        assert!(is_empty_payload("[]"));
        // `""` / `0` / `false` -> NOT empty (really stored).
        assert!(!is_empty_payload("\"\""));
        assert!(!is_empty_payload("0"));
        assert!(!is_empty_payload("false"));
        // Non-empty values.
        assert!(!is_empty_payload("\"x\""));
        assert!(!is_empty_payload("[1]"));
        // Not JSON at all: Python's `==` is False, so it is stored verbatim.
        assert!(!is_empty_payload("not json"));
        assert!(!is_empty_payload(""));
    }

    #[test]
    fn ttl_is_clamped_by_the_manifest_ceiling() {
        assert_eq!(clamp_ttl(7 * 24 * 3600, 168 * 3600), 168 * 3600);
        assert_eq!(clamp_ttl(0, 168 * 3600), 168 * 3600);
        assert_eq!(clamp_ttl(60, 168 * 3600), 60);
        assert_eq!(clamp_ttl(60, 0), 0);
    }

    #[test]
    fn expiry_is_strictly_greater_like_python() {
        let value = CachedValue {
            value: "x".into(),
            stored_at: 1_000,
            ttl_secs: 100,
        };
        assert!(
            !value.is_expired(1_100),
            "exactly at the TTL is still fresh"
        );
        assert!(value.is_expired(1_101));
    }

    #[test]
    fn file_store_round_trips_and_unlinks_on_delete() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = FileCacheStore::open(dir.path()).expect("open");
        let value = CachedValue {
            value: "\"stored\"".into(),
            stored_at: 42,
            ttl_secs: 60,
        };
        store
            .put("tmdb_id:v3:movie:603", value.clone())
            .expect("put");
        assert_eq!(store.get("tmdb_id:v3:movie:603").expect("get"), Some(value));
        assert!(store.path_of("tmdb_id:v3:movie:603").is_file());
        store.delete("tmdb_id:v3:movie:603").expect("delete");
        assert_eq!(store.get("tmdb_id:v3:movie:603").expect("get"), None);
    }

    #[test]
    fn file_store_treats_a_corrupt_entry_as_a_miss_and_removes_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = FileCacheStore::open(dir.path()).expect("open");
        let path = store.path_of("k");
        std::fs::write(&path, "{ truncated").expect("write");
        assert_eq!(store.get("k").expect("get"), None);
        assert!(!path.exists(), "the broken entry is unlinked (D-B4-04)");
    }
}

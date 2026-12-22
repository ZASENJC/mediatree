//! Which media libraries exist (Python: `config.py`).

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// The visible folders directly under the media directory, sorted; each is a library.
///
/// Empty when the media directory cannot be read.
#[must_use]
pub fn library_roots(media_dir: &Path) -> Vec<String> {
    let entries = fs::read_dir(media_dir).into_iter().flatten().flatten();
    let mut roots: Vec<_> = entries
        .filter(|entry| !entry.file_name().as_encoded_bytes().starts_with(b"."))
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .filter_map(|path| path.into_os_string().into_string().ok())
        .collect();
    roots.sort_unstable();
    roots
}

/// The library a request means, whether it is written differently or reached through a link.
///
/// Without any known library every path is accepted, as in Python.
#[must_use]
pub fn canonical_library(requested: &str, roots: &[String]) -> Option<String> {
    let requested = requested.trim();
    if requested.is_empty() {
        return None;
    }
    if roots.iter().any(|root| root == requested) {
        return Some(requested.to_owned());
    }
    let resolved = fs::canonicalize(requested).ok();
    if roots.is_empty() {
        let folder = resolved.filter(|path| path.is_dir());
        let folder = folder.and_then(|path| path.into_os_string().into_string().ok());
        return Some(folder.unwrap_or_else(|| requested.to_owned()));
    }
    let resolved = resolved?;
    let id = |path: &Path| fs::metadata(path).map(|found| (found.dev(), found.ino()));
    let wanted = id(&resolved).ok()?;
    let by_path = roots.iter().find(|root| Path::new(root) == resolved);
    let by_file = || {
        let same = |root: &&String| id(Path::new(root)).is_ok_and(|found| found == wanted);
        roots.iter().find(same)
    };
    by_path.or_else(by_file).cloned()
}

//! 请求里的 `media_root` 指哪个媒体库。

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// 媒体目录下一层的可见目录，每个是一个媒体库。
fn library_roots(media_dir: &Path) -> Vec<String> {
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

/// 写法不同或经过链接的路径也认得。一个媒体库都没有时，任何路径都接受。
#[must_use]
pub fn canonical_library(media_dir: &Path, requested: &str) -> Option<String> {
    let roots = library_roots(media_dir);
    let requested = requested.trim();
    if roots.iter().any(|root| root == requested) {
        return Some(requested.to_owned());
    }
    let resolved = fs::canonicalize(requested).ok();
    if roots.is_empty() {
        let folder = resolved.filter(|path| path.is_dir());
        let folder = folder.and_then(|path| path.into_os_string().into_string().ok());
        return Some(folder.unwrap_or_else(|| requested.to_owned()));
    }
    let id = |path: &Path| {
        fs::metadata(path)
            .ok()
            .map(|found| (found.dev(), found.ino()))
    };
    let wanted = id(&resolved?)?;
    let same = |root: &String| id(Path::new(root)) == Some(wanted);
    roots.into_iter().find(same)
}
